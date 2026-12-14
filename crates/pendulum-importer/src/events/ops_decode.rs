use pendulum_schema::{MapSpawn, SpawnAnchor};

use crate::campaign::OVERWORLD_MAP_COUNT;
use crate::events::phase::{LeafStmt, StateKey, Stmt};
use crate::events_ops::{DecompileCtx, DecompileState};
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
