use std::collections::BTreeMap;

use pendulum_schema::{DialogueEntry, MapSpawn, SpawnAnchor};

use crate::campaign::OVERWORLD_MAP_COUNT;
use crate::events::controllers::{is_backward_spin_wait_slice, is_early_exit_slice};
use crate::events::phase::{CondExpr, LeafStmt, StateKey, Stmt, push_conditional_stmt};
use crate::events_mem::{rom_local_var_name, split_then_else_branch};
use crate::events_ops::{
    ActorTarget, DecompileCtx, DecompileState, MAX_BRANCH_DEPTH, decompile_slice,
    decompile_two_way_branch, sanitize_choice_label,
};
use crate::maps::{OVERWORLD_LOC_BASE, decode_exit_facing};

/// Adds the location's cropped metatile origin `(x0, y0)` onto local variables populated by
/// `get_player_pos` / `get_actor_pos` so imported Bank `$C0` `0x12`/`0x13` comparisons see
/// absolute cartridge metatile coordinates even on sub-cropped indoor maps.
pub(crate) fn push_cartridge_coord_offset(
    out: &mut Vec<Stmt>,
    vx_idx: u8,
    vy_idx: u8,
    bounds: crate::events_ops::LocInfo,
) {
    if bounds.x0 > 0 && vx_idx != vy_idx {
        let vx = rom_local_var_name(vx_idx);
        out.push(Stmt::Leaf(LeafStmt::sync_state(
            format!("add_var(\"{vx}\", {})", bounds.x0),
            vec![StateKey::RomLocal(vx_idx)],
            vec![StateKey::RomLocal(vx_idx)],
            None,
        )));
    }
    if bounds.y0 > 0 {
        let vy = rom_local_var_name(vy_idx);
        out.push(Stmt::Leaf(LeafStmt::sync_state(
            format!("add_var(\"{vy}\", {})", bounds.y0),
            vec![StateKey::RomLocal(vy_idx)],
            vec![StateKey::RomLocal(vy_idx)],
            None,
        )));
    }
}

/// Decodes a 3-byte `0xF1` color-math fade opcode (`col`, `param`) into a timed visual statement.
pub(crate) fn decode_color_fade_stmt(col: u8, param: u8) -> Stmt {
    let alpha_pct = ((u16::from(col & 0x1F) * 100) / 31).min(100) as u8;
    let ticks = (u16::from(param & 0x7F).max(1) * 4).clamp(4, 60);
    let line = if alpha_pct == 0 {
        format!("fade_screen(0, {ticks})")
    } else if (param & 0x80) != 0 {
        format!("fade_screen({alpha_pct}, {ticks}, 0, 0, 0)")
    } else {
        let r = if (col & 0x20) != 0 { 255 } else { 0 };
        let g = if (col & 0x40) != 0 { 255 } else { 0 };
        let b = if (col & 0x80) != 0 { 255 } else { 0 };
        format!("fade_screen({alpha_pct}, {ticks}, {r}, {g}, {b})")
    };
    Stmt::Leaf(LeafStmt::visual_timed(line, ticks))
}

/// Decodes a 3-byte `0xD8` battle encounter opcode into a barrier statement.
pub(crate) fn emit_battle_op(
    ctx: &DecompileCtx<'_>,
    pos: usize,
    state: &mut DecompileState<'_>,
    out: &mut Vec<Stmt>,
) {
    let ev = ctx.ev;
    let encounter = format!("enc_{}_{:02x}_{:02x}", ctx.map_id, ev[pos + 1], ev[pos + 2]);
    // Single-screen 256x224 rooms (`32x28` 8px tiles) have a fixed `(0, 0)` viewport even
    // without an explicit `0xE7` camera scroll, so `start_field_battle` can filter visible actors.
    let single_screen = ctx.bounds.width == 32 && ctx.bounds.height == 28;
    if let Some(args) = ctx
        .field_candidates
        .filter(|_| state.scrolled || single_screen)
    {
        // $C1:845A calls $FD:AAB0 on victory, flee, and defeat to rebuild the
        // removal byte from the eight per-slot marks at $7E:AE85+k.
        let removed = crate::events_mem::rom_global_var_name(0xee, true);
        out.push(Stmt::Leaf(LeafStmt::barrier(
            format!(r#"start_field_battle("{encounter}", {args}, removed_slots="{removed}")"#),
            Vec::new(),
            vec![StateKey::RomGlobalByte(0x01ee)],
        )));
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
            let quoted: Vec<String> = enemies.into_iter().map(|id| format!(r#""{id}""#)).collect();
            out.push(Stmt::Leaf(LeafStmt::barrier(
                format!(r#"start_battle("{encounter}", {})"#, quoted.join(", ")),
                Vec::new(),
                Vec::new(),
            )));
        }
    }
    state.scrolled = false;
}

/// Decodes a 5-byte `0xDC..=0xE2` warp opcode and records any synthesized destination spawn.
pub(crate) fn emit_warp_op(
    ctx: &DecompileCtx<'_>,
    pos: usize,
    op: u8,
    state: &mut DecompileState<'_>,
    out: &mut Vec<Stmt>,
) {
    let ev = ctx.ev;
    let dst_word = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
    let target_loc = usize::from(dst_word & 0x01FF);
    let target_map =
        if (OVERWORLD_LOC_BASE..OVERWORLD_LOC_BASE + OVERWORLD_MAP_COUNT).contains(&target_loc) {
            format!("ow_{:02}", target_loc - OVERWORLD_LOC_BASE)
        } else {
            format!("loc_{target_loc:03}")
        };
    if let Some(&info) = ctx.warp_targets.get(&target_map) {
        if matches!(op, 0xDC | 0xDD) {
            out.push(Stmt::Leaf(LeafStmt::visual_timed(
                "portal_effect(45)".to_string(),
                45,
            )));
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
                    (dst_x.saturating_sub(info.tx0) * 2).min(usize::from(info.width - 1)) as u16,
                    (dst_y.saturating_sub(info.ty0) * 2).min(usize::from(info.height - 1)) as u16,
                )
            };
            let facing = decode_exit_facing(dst_word);
            let sid = format!("ev_{spawn_x}_{spawn_y}_{facing}");
            if let Some(extra_spawns) = state.extra_spawns.as_deref_mut() {
                extra_spawns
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
            }
            sid
        } else {
            "default".to_string()
        };
        out.push(Stmt::Leaf(LeafStmt::barrier(
            format!("warp(\"{target_map}\", \"{spawn_id}\")"),
            Vec::new(),
            Vec::new(),
        )));
    }
}

fn extract_choice_options(entry: &DialogueEntry, line_spec: u8) -> Vec<(u8, String)> {
    let first = (line_spec >> 2) & 0x03;
    let last = line_spec & 0x03;
    let range = if first < last {
        first..=last
    } else {
        first..=(first.saturating_add(1).min(3))
    };
    let count = usize::from(range.end() - range.start() + 1);
    range
        .enumerate()
        .map(|(offset, line_idx)| {
            let label = entry
                .lines
                .get(usize::from(line_idx))
                .map(|line| sanitize_choice_label(line))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if count == 2 {
                        if offset == 0 {
                            "Yes".to_string()
                        } else {
                            "No".to_string()
                        }
                    } else {
                        format!("Option {}", offset + 1)
                    }
                });
            (line_idx, label)
        })
        .collect()
}

/// Decodes a 3-byte `0xC0`/`0xC3`/`0xC4` decision box and folds any immediately following
/// retail `0x1A` (or synthetic `0x12`) choice branches into a structured `choice(...)` block.
pub(crate) fn emit_choice_op(
    ctx: &DecompileCtx<'_>,
    pos: usize,
    ln: usize,
    end: usize,
    state: &mut DecompileState<'_>,
    out: &mut Vec<Stmt>,
) -> Option<usize> {
    let ev = ctx.ev;
    let tbl = state.str_table?;
    let key = format!("dlg.{tbl:06x}.{:03}", ev[pos + 1]);
    let &entry = ctx.valid_dialogue.get(key.as_str())?;
    let option_specs = extract_choice_options(entry, ev[pos + 2]);
    let next = pos + ln;

    if state.indent_depth + 2 < MAX_BRANCH_DEPTH {
        // Retail pattern: one or more consecutive `0x1A <line_idx> <rel_skip>` branches.
        if next + 3 <= end && ev[next] == 0x1A {
            let mut bodies: BTreeMap<u8, Vec<Stmt>> = BTreeMap::new();
            let mut cursor = next;
            let mut consumed_any = false;

            while cursor + 3 <= end && ev[cursor] == 0x1A {
                let val = ev[cursor + 1];
                let target = cursor + 2 + usize::from(ev[cursor + 2]);
                if target < cursor + 3
                    || target > end
                    || !option_specs.iter().any(|(idx, _)| *idx == val)
                    || bodies.contains_key(&val)
                {
                    break;
                }
                let (then_stmts, else_stmts, after_branch) = decompile_two_way_branch(
                    ctx,
                    cursor + 3,
                    target,
                    end,
                    state,
                    state.indent_depth + 2,
                );
                bodies.insert(val, then_stmts);
                consumed_any = true;
                cursor = after_branch;

                if !else_stmts.is_empty() {
                    for (other_idx, _) in &option_specs {
                        if !bodies.contains_key(other_idx) {
                            bodies.insert(*other_idx, else_stmts.clone());
                        }
                    }
                    break;
                }
            }

            if consumed_any {
                let any_non_empty = bodies.values().any(|b| !b.is_empty());
                if any_non_empty {
                    let options = option_specs
                        .into_iter()
                        .map(|(idx, label)| (label, bodies.remove(&idx).unwrap_or_default()))
                        .collect();
                    out.push(Stmt::Choice {
                        dialogue_id: key,
                        options,
                    });
                } else {
                    out.push(Stmt::Leaf(LeafStmt::barrier(
                        format!("say(\"{key}\")"),
                        Vec::new(),
                        Vec::new(),
                    )));
                }
                return Some(cursor);
            }
        }

        // Synthetic/local-var fallback: `0x12 <slot> <0|1> <eq|ne> <rel_skip>`.
        if next + 5 <= end && ev[next] == 0x12 && option_specs.len() >= 2 {
            let val = ev[next + 2];
            let cmp_op = ev[next + 3] & 0x7F;
            let target = next + 4 + usize::from(ev[next + 4]);
            if (cmp_op == 0x00 || cmp_op == 0x01) && val <= 1 && target >= next + 5 && target <= end
            {
                let (then_stmts, else_stmts, after_branch) = decompile_two_way_branch(
                    ctx,
                    next + 5,
                    target,
                    end,
                    state,
                    state.indent_depth + 2,
                );
                if then_stmts.is_empty() && else_stmts.is_empty() {
                    out.push(Stmt::Leaf(LeafStmt::barrier(
                        format!("say(\"{key}\")"),
                        Vec::new(),
                        Vec::new(),
                    )));
                } else {
                    let then_is_opt0 = (val == 0 && cmp_op == 0x00) || (val == 1 && cmp_op == 0x01);
                    let (opt0_body, opt1_body) = if then_is_opt0 {
                        (then_stmts, else_stmts)
                    } else {
                        (else_stmts, then_stmts)
                    };
                    out.push(Stmt::Choice {
                        dialogue_id: key,
                        options: vec![
                            (option_specs[0].1.clone(), opt0_body),
                            (option_specs[1].1.clone(), opt1_body),
                        ],
                    });
                }
                return Some(after_branch);
            }
        }
    }

    out.push(Stmt::Leaf(LeafStmt::barrier(
        format!("say(\"{key}\")"),
        Vec::new(),
        Vec::new(),
    )));
    Some(next)
}

/// Decodes a branch opcode (`0x12..=0x16`, `0x18`, `0x1A`), folding `if cond { 0xB2/0x00/0x11 } rest`
/// early-exit guards into `if not cond { rest }` so post-`0x00` cutscenes respect exit guards.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_branch_with_early_exit(
    ctx: &DecompileCtx<'_>,
    cond: CondExpr,
    branch_pos: usize,
    body_start: usize,
    target: usize,
    end: usize,
    state: &mut DecompileState<'_>,
    out: &mut Vec<Stmt>,
) -> usize {
    let (then_end, else_range, next_pos) = split_then_else_branch(ctx.ev, body_start, target, end);
    let (then_stmts, mut else_stmts, after_branch) =
        decompile_two_way_branch(ctx, body_start, target, end, state, state.indent_depth + 1);
    let local_slot = match &cond {
        CondExpr::Var {
            key: StateKey::RomLocal(slot),
            ..
        }
        | CondExpr::VarCmp {
            lhs_key: StateKey::RomLocal(slot),
            ..
        } => Some(*slot),
        _ => None,
    };
    let is_local_spin_wait = local_slot.is_some_and(|slot| {
        is_backward_spin_wait_slice(ctx.ev, branch_pos, body_start, then_end)
            && ctx.written_local_vars.contains(&slot)
    });
    let early_exit = if is_local_spin_wait {
        false
    } else {
        is_early_exit_slice(ctx.ev, body_start, then_end)
    };
    if is_local_spin_wait {
        // Coroutine handshake spin-wait on a local var written elsewhere in this event script
        // (e.g. Black Omen `loc_107` `rom_7f02_0b`): preserve a bounded wait/visual cue instead
        // of folding the post-wait sequence into an unreachable `else`.
        let mut wait_then = then_stmts;
        if wait_then.is_empty() {
            wait_then.push(Stmt::Leaf(LeafStmt::wait("wait(4)".to_string(), 4)));
        }
        push_conditional_stmt(out, cond, wait_then, else_stmts);
        return after_branch;
    }
    if else_range.is_none() && early_exit {
        let mut rest_state = DecompileState {
            root_obj_idx: state.root_obj_idx,
            actor_target: state.actor_target,
            move_speed_subpx: state.move_speed_subpx,
            str_table: state.str_table,
            indent_depth: state.indent_depth + 1,
            branch_depth: state.branch_depth + 1,
            scrolled: state.scrolled,
            has_switch_reg: state.has_switch_reg,
            call_depth: state.call_depth,
            remaining_calls: &mut *state.remaining_calls,
            call_stack: &mut *state.call_stack,
            extra_spawns: state.extra_spawns.as_deref_mut(),
            dropped_wake_ops: state.dropped_wake_ops.as_deref_mut(),
            current_actor_enemy: state.current_actor_enemy,
            in_map_load_slot: state.in_map_load_slot,
            copies: state.copies.branch(),
        };
        else_stmts.extend(decompile_slice(ctx, next_pos, end, &mut rest_state));
        push_conditional_stmt(out, cond, then_stmts, else_stmts);
        return end;
    }
    push_conditional_stmt(out, cond, then_stmts, else_stmts);
    after_branch
}

/// Decodes extended SNES Bank `$C0` event opcodes (animations, poses, sprite priority,
/// coordinate/facing queries, vector movement, frame yields, and volume fades).
pub(crate) fn emit_extended_event_op(
    ctx: &DecompileCtx<'_>,
    pos: usize,
    ln: usize,
    op: u8,
    state: &DecompileState<'_>,
    out: &mut Vec<Stmt>,
) {
    let ev = ctx.ev;
    match op {
        // $C0:65AA — read object metatile coords into local vars (var_x, var_y).
        0x21 if ln >= 4 && (ev[pos + 1] & 1) == 0 => {
            let target_obj = usize::from(ev[pos + 1] >> 1);
            if target_obj < ctx.n_objs && ctx.is_spawned_actor(target_obj, state.root_obj_idx) {
                let actor_id = format!("obj_{target_obj:02}");
                let vx_idx = ev[pos + 2];
                let vy_idx = ev[pos + 3];
                let vx = rom_local_var_name(vx_idx);
                let vy = rom_local_var_name(vy_idx);
                out.push(Stmt::Leaf(LeafStmt::sync_state(
                    format!("get_actor_pos(\"{actor_id}\", \"{vx}\", \"{vy}\")"),
                    Vec::new(),
                    vec![StateKey::RomLocal(vx_idx), StateKey::RomLocal(vy_idx)],
                    None,
                )));
                push_cartridge_coord_offset(out, vx_idx, vy_idx, ctx.bounds);
            }
        }
        // $C0:65EB — read PC metatile coords into local vars (var_x, var_y).
        0x22 if ln >= 4 => {
            let vx_idx = ev[pos + 2];
            let vy_idx = ev[pos + 3];
            let vx = rom_local_var_name(vx_idx);
            let vy = rom_local_var_name(vy_idx);
            out.push(Stmt::Leaf(LeafStmt::sync_state(
                format!("get_player_pos(\"{vx}\", \"{vy}\")"),
                Vec::new(),
                vec![StateKey::RomLocal(vx_idx), StateKey::RomLocal(vy_idx)],
                None,
            )));
            push_cartridge_coord_offset(out, vx_idx, vy_idx, ctx.bounds);
        }
        // $C0:65F8 — read object facing direction (0..3) into local var.
        0x23 if ln >= 3 && (ev[pos + 1] & 1) == 0 => {
            let target_obj = usize::from(ev[pos + 1] >> 1);
            if target_obj < ctx.n_objs && ctx.is_spawned_actor(target_obj, state.root_obj_idx) {
                let actor_id = format!("obj_{target_obj:02}");
                let dst_idx = ev[pos + 2];
                let dst = rom_local_var_name(dst_idx);
                out.push(Stmt::Leaf(LeafStmt::sync_state(
                    format!("get_actor_facing(\"{actor_id}\", \"{dst}\")"),
                    Vec::new(),
                    vec![StateKey::RomLocal(dst_idx)],
                    None,
                )));
            }
        }
        // $C0:661F — read PC facing direction (0..3) into local var.
        0x24 if ln >= 3 => {
            let dst_idx = ev[pos + 2];
            let dst = rom_local_var_name(dst_idx);
            out.push(Stmt::Leaf(LeafStmt::sync_state(
                format!("get_player_facing(\"{dst}\")"),
                Vec::new(),
                vec![StateKey::RomLocal(dst_idx)],
                None,
            )));
        }
        // $C0:2E87 (`0xB3` anim 0) / $C0:2E8B (`0xB4` anim 1) / $C0:2F01 (`0xB7` finite loop) /
        // $C0:2E67 (`0xAA`) / $C0:2E9A (`0xAB`) — play actor animation.
        0xB3 | 0xB4 => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                let anim_id = u8::from(op == 0xB4);
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("play_actor_anim(\"{obj_id}\", {anim_id}, true)"),
                    obj_id.to_string(),
                )));
            }
        }
        0xAA | 0xAB | 0xB7 if ln >= 2 => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                let looping = op == 0xAA;
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("play_actor_anim(\"{obj_id}\", {}, {looping})", ev[pos + 1]),
                    obj_id.to_string(),
                )));
            }
        }
        // $C0:2FC6..$C0:2FD2 — 1-byte shorthand frame waits (`4`, `8`, `16`, `32` ticks).
        0xB9 | 0xBA | 0xBC | 0xBD => {
            let ticks: u16 = match op {
                0xB9 => 4,
                0xBA => 8,
                0xBC => 16,
                _ => 32,
            };
            out.push(Stmt::Leaf(LeafStmt::wait(format!("wait({ticks})"), ticks)));
        }
        // $C0:556C..$C0:5593 — set another spawned object's cardinal facing.
        0x1E | 0x1F | 0x25 | 0x26 if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
            let target_obj = usize::from(ev[pos + 1] >> 1);
            if target_obj < ctx.n_objs && ctx.is_spawned_actor(target_obj, state.root_obj_idx) {
                let dir = match op {
                    0x1E => "up",
                    0x1F => "down",
                    0x25 => "left",
                    _ => "right",
                };
                let actor_id = format!("obj_{target_obj:02}");
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("face_actor(\"{actor_id}\", \"{dir}\")"),
                    actor_id,
                )));
            }
        }
        // $C0:55A0 — turn current actor toward another spawned object.
        0xA8 if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
            let target_obj = usize::from(ev[pos + 1] >> 1);
            if let ActorTarget::Actor(obj_id) = state.actor_target
                && target_obj < ctx.n_objs
                && ctx.is_spawned_actor(target_obj, state.root_obj_idx)
            {
                let target_id = format!("obj_{target_obj:02}");
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("face_actor_actor(\"{obj_id}\", \"{target_id}\")"),
                    obj_id.to_string(),
                )));
            }
        }
        // $C0:4D06 (`0x7A` arc jump) & $C0:4FEA (`0x9A` move toward metatile).
        0x7A | 0x9A if ln >= 3 => {
            if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                let speed = if op == 0x7A {
                    Some(128u16)
                } else {
                    state.move_speed_subpx
                };
                match (state.actor_target, speed) {
                    (ActorTarget::Actor(obj_id), Some(spd)) => {
                        out.push(Stmt::Leaf(LeafStmt::actor_move(
                            format!("move_actor(\"{obj_id}\", {tx}, {ty}, {spd})"),
                            obj_id.to_string(),
                        )));
                    }
                    (ActorTarget::Actor(obj_id), None) => {
                        out.push(Stmt::Leaf(LeafStmt::actor_move(
                            format!("move_actor(\"{obj_id}\", {tx}, {ty})"),
                            obj_id.to_string(),
                        )));
                    }
                    (ActorTarget::Player, Some(spd)) => {
                        out.push(Stmt::Leaf(LeafStmt::player_move(format!(
                            "move_player({tx}, {ty}, {spd})"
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
        }
        // $C0:4BC3 (`0x8C` snap) & $C0:5191 (`0xA1` walk) to metatile coords in local vars.
        0x8C | 0xA1 if ln >= 3 => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                let vx = rom_local_var_name(ev[pos + 1]);
                let vy = rom_local_var_name(ev[pos + 2]);
                let speed = if op == 0x8C {
                    crate::events_ops::SNAP_MOVE_SPEED_SUBPX
                } else {
                    state.move_speed_subpx.unwrap_or(24)
                };
                out.push(Stmt::Leaf(LeafStmt::actor_move(
                    format!("move_actor_vars(\"{obj_id}\", \"{vx}\", \"{vy}\", {speed})"),
                    obj_id.to_string(),
                )));
            }
        }
        // $C0:5215 (`0x94`), $C0:534A (`0x98`), $C0:52C0 (`0x9E`) — move actor toward target actor.
        0x94 | 0x98 | 0x9E if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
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
        // $C0:5410 (`0x95`), $C0:550E (`0x99`), $C0:54F5 (`0x9F`) — move actor toward player.
        0x95 | 0x99 | 0x9F if ln >= 2 => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                let line = match state.move_speed_subpx {
                    Some(spd) => format!("move_actor_to_player(\"{obj_id}\", {spd})"),
                    None => format!("move_actor_to_player(\"{obj_id}\")"),
                };
                out.push(Stmt::Leaf(LeafStmt::actor_move(line, obj_id.to_string())));
            }
        }
        // $C0:6D09 — write random byte from `$FE00,X` RNG table into local variable.
        0x7F if ln >= 2 => {
            let dst_idx = ev[pos + 1];
            let dst = rom_local_var_name(dst_idx);
            out.push(Stmt::Leaf(LeafStmt::sync_state(
                format!("random_var(\"{dst}\")"),
                Vec::new(),
                vec![StateKey::RomLocal(dst_idx)],
                None,
            )));
        }
        // $C0:4CE6 — set offscreen/invisible flag on current actor.
        0x7E => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_visible(\"{obj_id}\", false)"),
                    obj_id.to_string(),
                )));
            }
        }
        // $C0:3EE6 — BG scroll target in 8px tile units.
        0x2C if ln >= 3 => {
            if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                out.push(Stmt::Leaf(LeafStmt::visual_timed(
                    format!("camera_scroll({tx}, {ty}, 30)"),
                    30,
                )));
            }
        }
        // $C0:2F71 — hold static actor sprite pose.
        0xAC if ln >= 2 => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_pose(\"{obj_id}\", {})", ev[pos + 1]),
                    obj_id.to_string(),
                )));
            }
        }
        // $C0:2E8F — reset actor animation back to idle/walk loop.
        0xAE => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("reset_actor_anim(\"{obj_id}\")"),
                    obj_id.to_string(),
                )));
            }
        }
        // $C0:4C74 — set sprite draw priority byte.
        0x8E if ln >= 2 => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_priority(\"{obj_id}\", {})", ev[pos + 1]),
                    obj_id.to_string(),
                )));
            }
        }
        // $C0:5605 — turn actor toward target PC (player).
        0xA9 if ln >= 2 => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("face_actor_player(\"{obj_id}\")"),
                    obj_id.to_string(),
                )));
            }
        }
        // $C0:4E73 (`0x92` vector move with facing) / $C0:4EC7 (`0x9C`) / $C0:4F0A (`0x9D`):
        // vector move `(angle, steps)` along current speed.
        0x92 | 0x9C | 0x9D if ln >= 3 => {
            let angle = ev[pos + 1];
            let steps = ev[pos + 2];
            if steps > 0 {
                match (state.actor_target, state.move_speed_subpx) {
                    (ActorTarget::Actor(obj_id), Some(speed)) => {
                        out.push(Stmt::Leaf(LeafStmt::actor_move(
                            format!("move_actor_vector(\"{obj_id}\", {angle}, {steps}, {speed})"),
                            obj_id.to_string(),
                        )));
                    }
                    (ActorTarget::Actor(obj_id), None) => {
                        out.push(Stmt::Leaf(LeafStmt::actor_move(
                            format!("move_actor_vector(\"{obj_id}\", {angle}, {steps})"),
                            obj_id.to_string(),
                        )));
                    }
                    (ActorTarget::Player, Some(speed)) => {
                        out.push(Stmt::Leaf(LeafStmt::player_move(format!(
                            "move_player_vector({angle}, {steps}, {speed})"
                        ))));
                    }
                    (ActorTarget::Player, None) => {
                        out.push(Stmt::Leaf(LeafStmt::player_move(format!(
                            "move_player_vector({angle}, {steps})"
                        ))));
                    }
                    (ActorTarget::None, _) => {}
                }
            }
        }
        // $C0:353F — yield 1 frame before continuing handler.
        0xB1 => {
            out.push(Stmt::Leaf(LeafStmt::wait("wait(1)".to_string(), 1)));
        }
        // $C0:3C4C — audio volume ramp `(speed, target_vol)`: fade-to-silence stops music;
        // non-zero target volume ramps linear music volume scale non-blockingly.
        0xEB if ln >= 3 => {
            let target_vol = ev[pos + 2];
            if target_vol == 0 {
                out.push(Stmt::Leaf(LeafStmt::music("stop_music()".to_string())));
            } else {
                let volume_pct = ((u16::from(target_vol) * 100 + 127) / 255).clamp(1, 100);
                let ticks = u16::from(ev[pos + 1]);
                out.push(Stmt::Leaf(LeafStmt::music(format!(
                    "set_music_volume({volume_pct}, {ticks})"
                ))));
            }
        }
        // Delegate remaining Bank `$C0` opcodes (`0x08`, `0x09`, `0x29`, `0x2E`, `0x2F`, `0x33`,
        // `0x47`, `0x4E`, `0x88`, `0x8A`, `0x8F`, `0xAF`, `0xC7`, `0xD5`, `0xF9`, `0xFA`, `0xFE`, `0xFF`).
        _ => crate::events::ops_ext::emit_remaining_event_op(ctx, pos, ln, op, state, out),
    }
}
