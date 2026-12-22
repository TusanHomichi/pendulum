use std::collections::BTreeMap;

use pendulum_schema::{DialogueEntry, MapSpawn, SpawnAnchor};

use crate::campaign::OVERWORLD_MAP_COUNT;
use crate::events::phase::{LeafStmt, StateKey, Stmt};
use crate::events_ops::{
    DecompileCtx, DecompileState, MAX_BRANCH_DEPTH, decompile_two_way_branch, sanitize_choice_label,
};
use crate::maps::{OVERWORLD_LOC_BASE, decode_exit_facing};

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
    if let Some(args) = ctx.field_candidates.filter(|_| state.scrolled) {
        // $C1:845A calls $FD:AAB0 to rebuild the removal byte
        // from eight per-slot marks. Only victory is verified.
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
                    if let Some((other_idx, _)) = option_specs
                        .iter()
                        .find(|(idx, _)| !bodies.contains_key(idx))
                    {
                        bodies.insert(*other_idx, else_stmts);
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
