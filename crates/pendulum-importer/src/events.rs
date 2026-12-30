pub(crate) mod controllers;
pub(crate) mod copies;
pub(crate) mod ops_decode;
pub(crate) mod ops_ext;
pub(crate) mod phase;

use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{ActorSpawn, DialogueEntry, MapDef, MapKind, MapSpawn};

use self::controllers::{
    detect_player_coord_vars, detect_polled_player_coord_vars, extract_coord_poll_triggers,
    find_post_init_start, is_controller_post_cutscene, is_obj0_post_cutscene,
    snap_to_nearest_walkable,
};
use self::copies::TileCopySink;
use self::ops_decode::push_cartridge_coord_offset;
use self::phase::{
    LeafStmt, StateKey, Stmt, assemble_init_handler_audited, collect_referenced_flags,
    contains_copy_tiles, reads_local_before_write, render_stmts,
};
use crate::events_init::{
    InitProbe, collect_written_local_vars, decompile_actor_init_setup, init_has_spriteless_path,
    probe_object_init,
};
use crate::events_mem::{op_len, rom_local_var_name};
use crate::events_ops::{
    ActorTarget, DecompileCtx, DecompileState, LocInfo, MAX_INLINED_CALLS_PER_HANDLER,
    OBJ_SLOT_TABLE_BYTES, WarpTargetInfo, decompile_slice, decompile_slice_with_stop, fn_range,
    obj_slot,
};
use crate::export::ImportError;
use crate::maps::{
    INDOOR_LOCATION_COUNT, LOCATION_STRIDE, LOCATION_TABLE_OFFSET, RawMap, load_raw_map_cached,
    location_metatile_bounds, location_metatile_origin,
};
use crate::rom::RomImage;
use crate::text::EVENT_PTR_TABLE_OFFSET;
use crate::tile_copy::{MapTileCopyReqs, StaticShapeProof, TileCopyImportAudit};
use crate::tilesets::decompress_snes_ptr;

#[cfg(test)]
use crate::campaign::OVERWORLD_MAP_COUNT;
#[cfg(test)]
use crate::events_mem::{rom_set_flag_name, rom_test_flag_name};

/// One decompiled `.script` source file keyed by map ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedScript {
    pub id: String,
    pub source: String,
}

/// Optional validated record ID sets used to guard emitted script references.
#[derive(Debug, Clone, Default)]
pub struct EventContextTables<'a> {
    pub valid_items: Option<&'a BTreeSet<String>>,
    pub valid_shops: Option<&'a BTreeSet<String>>,
    pub valid_enemies: Option<&'a BTreeSet<String>>,
    pub valid_characters: Option<&'a BTreeSet<String>>,
}

/// Output of location-event decompilation and actor extraction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractedEvents {
    pub scripts: Vec<ExtractedScript>,
    pub npc_indices: Vec<usize>,
    pub actor_spawns: usize,
    pub referenced_flags: BTreeSet<String>,
    pub tile_copy_reqs: BTreeMap<String, MapTileCopyReqs>,
    pub tile_copy_audit: TileCopyImportAudit,
    /// Number of non-empty `0x0C` object wake targets skipped because they were not inlined.
    pub dropped_wake_ops: usize,
}

// A later load can change both the enemy type and the battle record.
// Check callable slots even if they were not inlined. A slot aliasing
// its own init is not a second load. $7E can leave a hidden actor eligible
// for battle, which cannot be inferred from ordinary visibility.
fn has_dynamic_enemy(ev: &[u8], starts: &[usize], n_objs: usize) -> bool {
    let mut checked = BTreeSet::new();
    for obj in 1..n_objs {
        let init = obj_slot(ev, obj, 0);
        for slot in 0..16 {
            let start = obj_slot(ev, obj, slot);
            let is_init = start == init;
            if !checked.insert((start, is_init)) {
                continue;
            }
            if let Some((mut pos, end)) = fn_range(ev, starts, start) {
                while pos < end {
                    let len = op_len(ev, pos, end).clamp(1, end - pos);
                    if ev[pos] == 0x7E || (ev[pos] == 0x83 && (!is_init || len < 3)) {
                        return true;
                    }
                    pos += len;
                }
            }
        }
    }
    false
}

// $C0:0617 visits objects in descending order, excluding object zero.
// Use the live roster only if every probed enemy has a single ordinary
// load, an actor on the cropped map and a representable battle record.
fn field_candidates(
    probes: &[Option<InitProbe>],
    valid: Option<&BTreeSet<String>>,
) -> Option<String> {
    let mut args = Vec::new();
    for (index, probe) in probes.iter().enumerate().skip(1).rev() {
        let Some(p) = probe else { continue };
        let Some(id) = p.enemy_id else { continue };
        if p.is_pc {
            continue;
        }
        let enemy = format!("enemy_{id:03}");
        if p.pos.is_none() || p.npc_id.is_some() || valid.is_some_and(|ids| !ids.contains(&enemy)) {
            return None;
        }
        // $C0:4799 encodes the slot in the low nibble. Bit 7 selects
        // type 6, which needs a battle flag the engine does not model.
        let raw = p.enemy_slot?;
        let nibble = raw & 15;
        if raw & 0x80 != 0 || !(3..=10).contains(&nibble) {
            return None;
        }
        args.push(format!(r#""obj_{index:02}", "{enemy}", {}"#, nibble - 3));
    }
    (!args.is_empty()).then(|| args.join(", "))
}

/// Decompiles location event scripts from the ROM, populates [`MapDef::actors`] and
/// [`MapDef::script`], and returns readable `.script` files plus referenced NPC packet IDs.
pub fn extract_location_events(
    rom: &RomImage,
    maps: &mut [MapDef],
    dialogue_tables: &BTreeMap<String, BTreeMap<String, DialogueEntry>>,
) -> Result<ExtractedEvents, ImportError> {
    extract_location_events_with_context(rom, maps, dialogue_tables, &EventContextTables::default())
}

/// Decompiles location events while checking emitted shop, item, enemy, and character IDs.
pub fn extract_location_events_with_context(
    rom: &RomImage,
    maps: &mut [MapDef],
    dialogue_tables: &BTreeMap<String, BTreeMap<String, DialogueEntry>>,
    context: &EventContextTables<'_>,
) -> Result<ExtractedEvents, ImportError> {
    let valid_dialogue: BTreeMap<&str, &DialogueEntry> = dialogue_tables
        .values()
        .flat_map(|tbl| tbl.iter().map(|(k, v)| (k.as_str(), v)))
        .collect();
    let mut warp_targets: BTreeMap<String, WarpTargetInfo> = BTreeMap::new();
    for map in maps.iter() {
        let (tx0, ty0, is_overworld) = if let Some(loc_id) = map
            .id
            .strip_prefix("loc_")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&id| id < INDOOR_LOCATION_COUNT)
        {
            let rec = rom.slice(
                LOCATION_TABLE_OFFSET + loc_id * LOCATION_STRIDE,
                LOCATION_STRIDE,
            )?;
            let (ox, oy) = location_metatile_origin(rec);
            (ox, oy, false)
        } else {
            (0, 0, map.kind == MapKind::Overworld)
        };
        warp_targets.insert(
            map.id.clone(),
            WarpTargetInfo {
                width: map.width,
                height: map.height,
                tx0,
                ty0,
                is_overworld,
            },
        );
    }

    let mut ev_cache: BTreeMap<usize, Option<Vec<u8>>> = BTreeMap::new();
    let mut raw_map_cache: BTreeMap<usize, Option<RawMap>> = BTreeMap::new();
    let mut npc_indices = BTreeSet::new();
    let mut referenced_flags = BTreeSet::new();
    let mut extra_spawns: BTreeMap<String, BTreeMap<String, MapSpawn>> = BTreeMap::new();
    let mut tile_copy_reqs: BTreeMap<String, MapTileCopyReqs> = BTreeMap::new();
    let mut tile_copy_audit = TileCopyImportAudit::default();
    let mut dropped_wake_ops = 0usize;
    let mut scripts = Vec::new();
    let mut actor_spawns = 0usize;

    for map in maps.iter_mut() {
        let Some(loc_id) = map
            .id
            .strip_prefix("loc_")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&id| id < INDOOR_LOCATION_COUNT)
        else {
            continue;
        };
        let rec = rom.slice(
            LOCATION_TABLE_OFFSET + loc_id * LOCATION_STRIDE,
            LOCATION_STRIDE,
        )?;
        let Some((x0, y0, x1, y1)) = location_metatile_bounds(rec, 256, 256) else {
            continue;
        };
        let mut bounds = LocInfo {
            ev_id: usize::from(u16::from_le_bytes([rec[8], rec[9]])),
            x0,
            y0,
            x1,
            y1,
            width: 0,
            height: 0,
        };
        bounds.clamp_to_map(map.width, map.height);

        let ev_opt = match ev_cache.get(&bounds.ev_id) {
            Some(cached) => cached.as_deref(),
            None => {
                let ptr_off = EVENT_PTR_TABLE_OFFSET + bounds.ev_id * 3;
                let loaded = if ptr_off + 3 <= rom.bytes().len() {
                    let ptr24 = rom.read_u24(ptr_off)?;
                    decompress_snes_ptr(rom, ptr24)?.filter(|bytes| {
                        !bytes.is_empty()
                            && bytes.len() > usize::from(bytes[0]) * OBJ_SLOT_TABLE_BYTES
                    })
                } else {
                    None
                };
                ev_cache.entry(bounds.ev_id).or_insert(loaded).as_deref()
            }
        };
        let Some(ev) = ev_opt else {
            continue;
        };

        let n_objs = usize::from(ev[0]);
        if n_objs == 0 {
            continue;
        }
        let fn_starts = collect_fn_starts(ev, n_objs);
        let default_str_table = find_default_string_table(ev, &fn_starts);

        let mut probes: Vec<Option<InitProbe>> = Vec::with_capacity(n_objs);
        let mut pc_objs = BTreeSet::new();
        let mut pc_obj_by_char = BTreeMap::new();
        let mut guaranteed_actors = BTreeSet::new();
        let mut map_enemies = Vec::new();
        for obj_idx in 0..n_objs {
            let f_init = obj_slot(ev, obj_idx, 0);
            let probe = fn_range(ev, &fn_starts, f_init)
                .map(|(i_start, i_end)| probe_object_init(ev, i_start, i_end, bounds));
            if let Some(p) = &probe {
                if p.is_pc && p.npc_pc_id.is_none() {
                    pc_objs.insert(obj_idx);
                    if let Some(pc_id) = p.pc_id {
                        pc_obj_by_char.entry(pc_id).or_insert(obj_idx);
                    }
                } else {
                    if let Some(eid) = p.enemy_id {
                        let enemy_id = format!("enemy_{eid:03}");
                        if context
                            .valid_enemies
                            .is_none_or(|valid| valid.contains(&enemy_id))
                            && !map_enemies.contains(&enemy_id)
                        {
                            map_enemies.push(enemy_id);
                        }
                    }
                    if p.pos.is_some()
                        && (p.npc_id.is_some() || p.enemy_id.is_some() || p.npc_pc_id.is_some())
                    {
                        guaranteed_actors.insert(obj_idx);
                    }
                }
            }
            probes.push(probe);
        }

        let field_candidates = field_candidates(&probes, context.valid_enemies)
            .filter(|_| !has_dynamic_enemy(ev, &fn_starts, n_objs));
        let written_local_vars = collect_written_local_vars(ev, &fn_starts);
        let coord_vars = detect_player_coord_vars(ev, &fn_starts);
        let polled_coord_vars = detect_polled_player_coord_vars(ev, &fn_starts);
        let raw_map_id = usize::from(u16::from_le_bytes([rec[4], rec[5]]));
        let shape_proof = load_raw_map_cached(rom, &mut raw_map_cache, raw_map_id)?
            .map(|raw| StaticShapeProof::new(raw, ev, &fn_starts));
        let mut handler_blocks: BTreeMap<(&'static str, String), Vec<String>> = BTreeMap::new();
        let mut spawned_obj_indices: Vec<(usize, String, bool)> = Vec::new();
        let mut coord_trigger_objs = BTreeSet::new();
        let mut coord_init_followups: Vec<(usize, Vec<self::phase::CondExpr>, usize, usize)> =
            Vec::new();

        let has_l3 = map.layers.iter().any(|l| l.name == "bg3");
        let mut map_tile_copy_reqs = MapTileCopyReqs::default();

        {
            let ctx = DecompileCtx {
                map_id: &map.id,
                has_l3,
                shape_proof: shape_proof.as_ref(),
                ev,
                bounds,
                n_objs,
                fn_starts: &fn_starts,
                pc_objs: &pc_objs,
                pc_obj_by_char: &pc_obj_by_char,
                guaranteed_actors: &guaranteed_actors,
                written_local_vars: &written_local_vars,
                map_enemies: &map_enemies,
                field_candidates: field_candidates.as_deref(),
                valid_dialogue: &valid_dialogue,
                warp_targets: &warp_targets,
                valid_items: context.valid_items,
                valid_shops: context.valid_shops,
                valid_enemies: context.valid_enemies,
                valid_characters: context.valid_characters,
            };

            // Objects `0..n_objs`: NPCs, enemies, out-of-party PC NPCs (`0x81`), and triggers.
            for (obj_idx, probe_opt) in probes.iter().enumerate() {
                let Some(probe) = probe_opt else {
                    continue;
                };
                if probe.is_pc && probe.npc_pc_id.is_none() {
                    continue;
                }

                let f_init = obj_slot(ev, obj_idx, 0);
                let f_act = obj_slot(ev, obj_idx, 1);
                let f_touch = obj_slot(ev, obj_idx, 2);
                let actor_id = format!("obj_{obj_idx:02}");

                // Coordinate-polling trigger objects (End of Time warp pillars in `loc_464`,
                // Lavos doorway in `loc_474`, corridor/boss triggers in `obj_00` or `obj_01..N`
                // like `loc_198` Yakra, `loc_047` Heckran, `loc_230` R-Series, `loc_135` Zombor,
                // and NPC-backed boss triggers like `loc_268` Geno Dome `obj_30` Mother Brain).
                if probe.enemy_id.is_none()
                    && probe.npc_pc_id.is_none()
                    && let Some((i_start, i_end)) = fn_range(ev, &fn_starts, f_init)
                    && let Some(post_start) = find_post_init_start(ev, i_start, i_end)
                {
                    let has_npc = probe.npc_id.is_some();
                    let trigs = extract_coord_poll_triggers(
                        ev,
                        post_start,
                        i_end,
                        bounds,
                        coord_vars,
                        probe.pos,
                        context.valid_items,
                        context.valid_characters,
                    );
                    let mut emitted_any = false;
                    for (t_idx, trig) in trigs.into_iter().enumerate() {
                        let trig_actor_id = if !has_npc && t_idx == 0 {
                            actor_id.clone()
                        } else if has_npc {
                            format!("{actor_id}_trig{t_idx}")
                        } else {
                            format!("{actor_id}_t{t_idx}")
                        };
                        let mut remaining_calls = MAX_INLINED_CALLS_PER_HANDLER;
                        let mut call_stack = BTreeSet::from([(obj_idx, i_start)]);
                        let mut trig_state = DecompileState {
                            root_obj_idx: Some(obj_idx),
                            actor_target: ActorTarget::Actor(&trig_actor_id),
                            move_speed_subpx: None,
                            str_table: default_str_table,
                            indent_depth: trig.pre_conds.len(),
                            branch_depth: trig.pre_conds.len(),
                            scrolled: false,
                            has_switch_reg: false,
                            call_depth: 0,
                            remaining_calls: &mut remaining_calls,
                            call_stack: &mut call_stack,
                            extra_spawns: Some(&mut extra_spawns),
                            dropped_wake_ops: Some(&mut dropped_wake_ops),
                            current_actor_enemy: None,
                            in_map_load_slot: false,
                            copies: TileCopySink::new(
                                &mut map_tile_copy_reqs,
                                &mut tile_copy_audit,
                            ),
                        };
                        let mut body_stmts =
                            decompile_slice(&ctx, trig.body_start, trig.body_end, &mut trig_state);
                        for cond in trig.pre_conds.into_iter().rev() {
                            if !body_stmts.is_empty() {
                                body_stmts = vec![Stmt::If {
                                    cond,
                                    then_body: body_stmts,
                                    else_body: Vec::new(),
                                }];
                            }
                        }
                        prepend_polled_player_pos(&mut body_stmts, polled_coord_vars, bounds);
                        let mut touch_body = Vec::new();
                        collect_referenced_flags(&body_stmts, &mut referenced_flags);
                        render_stmts(&body_stmts, 1, &mut touch_body);
                        if !touch_body.is_empty() {
                            let (trig_x, trig_y) = snap_to_nearest_walkable(
                                map,
                                trig.tile_x,
                                trig.tile_y,
                                trig.x_bounds,
                                trig.y_bounds,
                            );
                            map.actors.push(ActorSpawn {
                                id: trig_actor_id.clone(),
                                name: format!("Trigger {obj_idx:02}"),
                                sprite: "trigger".to_string(),
                                tile_x: trig_x,
                                tile_y: trig_y,
                                solid: false,
                                tint: [0, 0, 0, 0],
                            });
                            actor_spawns += 1;
                            spawned_obj_indices.push((obj_idx, trig_actor_id.clone(), false));
                            if let Some((f_conds, f_start, f_end)) = trig.init_followup {
                                coord_init_followups.push((obj_idx, f_conds, f_start, f_end));
                            }
                            handler_blocks.insert(("touch", trig_actor_id), touch_body);
                            emitted_any = true;
                        }
                    }
                    if emitted_any && !has_npc {
                        coord_trigger_objs.insert(obj_idx);
                        continue;
                    }
                }

                let Some((tile_x, tile_y)) = probe.pos else {
                    continue;
                };

                let actor_enemy = probe.enemy_id.map(|eid| format!("enemy_{eid:03}"));
                let mut act_body = Vec::new();
                if f_act != f_init
                    && let Some((a_start, a_end)) = fn_range(ev, &fn_starts, f_act)
                {
                    let mut remaining_calls = MAX_INLINED_CALLS_PER_HANDLER;
                    let mut call_stack = BTreeSet::from([(obj_idx, a_start)]);
                    let mut act_state = DecompileState {
                        root_obj_idx: Some(obj_idx),
                        actor_target: ActorTarget::Actor(&actor_id),
                        move_speed_subpx: None,
                        str_table: default_str_table,
                        indent_depth: 0,
                        branch_depth: 0,
                        scrolled: false,
                        has_switch_reg: false,
                        call_depth: 0,
                        remaining_calls: &mut remaining_calls,
                        call_stack: &mut call_stack,
                        extra_spawns: Some(&mut extra_spawns),
                        dropped_wake_ops: Some(&mut dropped_wake_ops),
                        current_actor_enemy: actor_enemy.as_deref(),
                        in_map_load_slot: false,
                        copies: TileCopySink::new(&mut map_tile_copy_reqs, &mut tile_copy_audit),
                    };
                    let mut act_stmts = decompile_slice(&ctx, a_start, a_end, &mut act_state);
                    prepend_polled_player_pos(&mut act_stmts, polled_coord_vars, bounds);
                    collect_referenced_flags(&act_stmts, &mut referenced_flags);
                    render_stmts(&act_stmts, 1, &mut act_body);
                }

                let mut touch_body = Vec::new();
                if f_touch != f_init
                    && let Some((t_start, t_end)) = fn_range(ev, &fn_starts, f_touch)
                {
                    let mut remaining_calls = MAX_INLINED_CALLS_PER_HANDLER;
                    let mut call_stack = BTreeSet::from([(obj_idx, t_start)]);
                    let mut touch_state = DecompileState {
                        root_obj_idx: Some(obj_idx),
                        actor_target: ActorTarget::Actor(&actor_id),
                        move_speed_subpx: None,
                        str_table: default_str_table,
                        indent_depth: 0,
                        branch_depth: 0,
                        scrolled: false,
                        has_switch_reg: false,
                        call_depth: 0,
                        remaining_calls: &mut remaining_calls,
                        call_stack: &mut call_stack,
                        extra_spawns: Some(&mut extra_spawns),
                        dropped_wake_ops: Some(&mut dropped_wake_ops),
                        current_actor_enemy: actor_enemy.as_deref(),
                        in_map_load_slot: false,
                        copies: TileCopySink::new(&mut map_tile_copy_reqs, &mut tile_copy_audit),
                    };
                    let mut touch_stmts = decompile_slice(&ctx, t_start, t_end, &mut touch_state);
                    prepend_polled_player_pos(&mut touch_stmts, polled_coord_vars, bounds);
                    collect_referenced_flags(&touch_stmts, &mut referenced_flags);
                    render_stmts(&touch_stmts, 1, &mut touch_body);
                }

                let cond_sprite = fn_range(ev, &fn_starts, f_init)
                    .is_some_and(|(s, e)| init_has_spriteless_path(ev, s, e));
                let (name, default_sprite, solid, default_tint) = if let Some(npc_id) = probe.npc_id
                {
                    npc_indices.insert(npc_id);
                    (
                        format!("NPC {npc_id:03}"),
                        format!("npc_{npc_id:03}"),
                        probe.solid.unwrap_or(true),
                        [235, 195, 95, 255],
                    )
                } else if let Some(enemy_id) = probe.enemy_id {
                    (
                        format!("Enemy {enemy_id:03}"),
                        format!("enemy_{enemy_id:03}"),
                        probe.solid.unwrap_or(true),
                        [225, 115, 110, 255],
                    )
                } else if let Some(pc_id) = probe.npc_pc_id {
                    (
                        format!("PC {pc_id}"),
                        format!("pc_{pc_id}"),
                        probe.solid.unwrap_or(true),
                        [255, 255, 255, 255],
                    )
                } else if !act_body.is_empty() || !touch_body.is_empty() {
                    (
                        format!("Trigger {obj_idx:02}"),
                        "trigger".to_string(),
                        false,
                        [0, 0, 0, 0],
                    )
                } else {
                    continue;
                };
                let (sprite, tint) = if cond_sprite {
                    ("trigger".to_string(), [0, 0, 0, 0])
                } else {
                    (default_sprite, default_tint)
                };
                map.actors.push(ActorSpawn {
                    id: actor_id.clone(),
                    name,
                    sprite,
                    tile_x,
                    tile_y,
                    solid,
                    tint,
                });
                actor_spawns += 1;
                spawned_obj_indices.push((obj_idx, actor_id.clone(), cond_sprite));

                if !act_body.is_empty() {
                    handler_blocks.insert(("activate", actor_id.clone()), act_body);
                }
                if !touch_body.is_empty() {
                    handler_blocks.insert(("touch", actor_id), touch_body);
                }
            }
        }

        // Now that all spawned actors (including trigger zones) are finalized, include them in
        // `guaranteed_actors` for `init("<map_id>")` so conditional init & `obj_00` can target them.
        for &(obj_idx, _, _) in &spawned_obj_indices {
            guaranteed_actors.insert(obj_idx);
        }

        let init_ctx = DecompileCtx {
            map_id: &map.id,
            has_l3,
            shape_proof: shape_proof.as_ref(),
            ev,
            bounds,
            n_objs,
            fn_starts: &fn_starts,
            pc_objs: &pc_objs,
            pc_obj_by_char: &pc_obj_by_char,
            guaranteed_actors: &guaranteed_actors,
            written_local_vars: &written_local_vars,
            map_enemies: &map_enemies,
            field_candidates: field_candidates.as_deref(),
            valid_dialogue: &valid_dialogue,
            warp_targets: &warp_targets,
            valid_items: context.valid_items,
            valid_shops: context.valid_shops,
            valid_enemies: context.valid_enemies,
            valid_characters: context.valid_characters,
        };

        let mut actor_inits = Vec::new();
        for (obj_idx, actor_id, cond_sprite) in &spawned_obj_indices {
            if *obj_idx == 0 {
                continue;
            }
            let f_init = obj_slot(ev, *obj_idx, 0);
            if let Some((i_start, i_end)) = fn_range(ev, &fn_starts, f_init) {
                let stmts = decompile_actor_init_setup(
                    &init_ctx,
                    *obj_idx,
                    actor_id,
                    i_start,
                    i_end,
                    *cond_sprite,
                    TileCopySink::new(&mut map_tile_copy_reqs, &mut tile_copy_audit),
                );
                if !stmts.is_empty() {
                    actor_inits.push(stmts);
                }
            }
        }

        // Retail map-load hook ordering:
        // 1. Non-yielding actor slot-0 & `obj_00` slot-0 pre-return setup (`$C0:56D4`/`$C0:5CC7`),
        // 2. `obj_00` slot `1` synchronous map-load tile copies (`$C0:595C`, before VRAM build),
        // 3. Any deferred yielding slot-0 ops followed by `obj_00` slot `0` story-gated post-init cutscene.
        let f_obj0_init = obj_slot(ev, 0, 0);
        let f_obj0_slot1 = obj_slot(ev, 0, 1);
        let mut init_calls_left = MAX_INLINED_CALLS_PER_HANDLER;
        let mut init_call_stack = BTreeSet::new();
        let mut init_str_table = default_str_table;
        let mut init_scrolled = false;
        let mut post_cutscene: Option<(usize, usize)> = None;
        let mut obj0_pre = Vec::new();

        if let Some((start, end)) = fn_range(ev, &fn_starts, f_obj0_init) {
            init_call_stack.insert((0, start));
            let mut init_state = DecompileState {
                root_obj_idx: None,
                actor_target: ActorTarget::None,
                move_speed_subpx: None,
                str_table: init_str_table,
                indent_depth: 0,
                branch_depth: 0,
                scrolled: init_scrolled,
                has_switch_reg: false,
                call_depth: 0,
                remaining_calls: &mut init_calls_left,
                call_stack: &mut init_call_stack,
                extra_spawns: Some(&mut extra_spawns),
                dropped_wake_ops: Some(&mut dropped_wake_ops),
                current_actor_enemy: None,
                in_map_load_slot: false,
                copies: TileCopySink::new(&mut map_tile_copy_reqs, &mut tile_copy_audit),
            };
            let (pre_stmts, stop_pos) =
                decompile_slice_with_stop(&init_ctx, start, end, &mut init_state);
            init_str_table = init_state.str_table;
            init_scrolled = init_state.scrolled;
            obj0_pre = pre_stmts;

            if stop_pos < end && ev[stop_pos] == 0x00 {
                let mut post_start = stop_pos + 1;
                while post_start < end && ev[post_start] == 0x00 {
                    post_start += 1;
                }
                if post_start < end
                    && !coord_trigger_objs.contains(&0)
                    && is_obj0_post_cutscene(ev, post_start, end)
                {
                    post_cutscene = Some((post_start, end));
                }
            }
        }

        let mut obj0_slot1 = Vec::new();
        if f_obj0_slot1 != f_obj0_init
            && let Some((s1_start, s1_end)) = fn_range(ev, &fn_starts, f_obj0_slot1)
        {
            let mut slot1_calls_left = MAX_INLINED_CALLS_PER_HANDLER;
            let mut slot1_call_stack = BTreeSet::from([(0, s1_start)]);
            let mut slot1_reqs = MapTileCopyReqs::default();
            let mut slot1_audit = TileCopyImportAudit::default();
            let mut slot1_state = DecompileState {
                root_obj_idx: None,
                actor_target: ActorTarget::None,
                move_speed_subpx: None,
                str_table: None,
                indent_depth: 0,
                branch_depth: 0,
                scrolled: false,
                has_switch_reg: false,
                call_depth: 0,
                remaining_calls: &mut slot1_calls_left,
                call_stack: &mut slot1_call_stack,
                extra_spawns: None,
                dropped_wake_ops: None,
                current_actor_enemy: None,
                in_map_load_slot: true,
                copies: TileCopySink::new(&mut slot1_reqs, &mut slot1_audit),
            };
            let slot1_stmts = decompile_slice(&init_ctx, s1_start, s1_end, &mut slot1_state);
            if contains_copy_tiles(&slot1_stmts) {
                obj0_slot1 = slot1_stmts;
                map_tile_copy_reqs.merge(slot1_reqs);
                tile_copy_audit.merge(slot1_audit);
            } else if slot1_audit.total_skipped() > 0 {
                tile_copy_audit.merge_skipped_copy_ops(&slot1_audit);
            }
        }

        let mut obj0_post = Vec::new();
        if let Some((post_start, end)) = post_cutscene {
            let mut post_state = DecompileState {
                root_obj_idx: None,
                actor_target: ActorTarget::None,
                move_speed_subpx: None,
                str_table: init_str_table,
                indent_depth: 0,
                branch_depth: 0,
                scrolled: init_scrolled,
                has_switch_reg: false,
                call_depth: 0,
                remaining_calls: &mut init_calls_left,
                call_stack: &mut init_call_stack,
                extra_spawns: Some(&mut extra_spawns),
                dropped_wake_ops: Some(&mut dropped_wake_ops),
                current_actor_enemy: None,
                in_map_load_slot: false,
                copies: TileCopySink::new(&mut map_tile_copy_reqs, &mut tile_copy_audit),
            };
            let (post_stmts, _) =
                decompile_slice_with_stop(&init_ctx, post_start, end, &mut post_state);
            obj0_post = post_stmts;
        }

        // Companion map-entry follow-up branches from dual-mode corridor triggers (e.g.,
        // `loc_120` `obj_17` recruiting `pc_2` and setting `story = 18` after `loc_108` flashback).
        for (obj_idx, f_conds, f_start, f_end) in coord_init_followups {
            let mut f_calls = MAX_INLINED_CALLS_PER_HANDLER;
            let mut f_stack = BTreeSet::from([(obj_idx, f_start)]);
            let mut f_state = DecompileState {
                root_obj_idx: None,
                actor_target: ActorTarget::None,
                move_speed_subpx: None,
                str_table: init_str_table,
                indent_depth: f_conds.len(),
                branch_depth: f_conds.len(),
                scrolled: false,
                has_switch_reg: false,
                call_depth: 0,
                remaining_calls: &mut f_calls,
                call_stack: &mut f_stack,
                extra_spawns: Some(&mut extra_spawns),
                dropped_wake_ops: Some(&mut dropped_wake_ops),
                current_actor_enemy: None,
                in_map_load_slot: false,
                copies: TileCopySink::new(&mut map_tile_copy_reqs, &mut tile_copy_audit),
            };
            let mut f_stmts = decompile_slice(&init_ctx, f_start, f_end, &mut f_state);
            for cond in f_conds.into_iter().rev() {
                if !f_stmts.is_empty() {
                    f_stmts = vec![Stmt::If {
                        cond,
                        then_body: f_stmts,
                        else_body: Vec::new(),
                    }];
                }
            }
            obj0_post.extend(f_stmts);
        }

        // Non-`obj_00` invisible story controllers (e.g., `loc_120` `obj_16`, `loc_122` `obj_23`/
        // `obj_24`, `loc_467` `obj_08`/`obj_09`) and boss-battle enemy controllers (e.g.,
        // `loc_467` `obj_10` Lavos Shell, `loc_475` `obj_08` Lavos Body). Ordinary NPC actors are
        // excluded because `obj_00` often removes them conditionally via `0x0A` before `0x00`.
        for (obj_idx, probe_opt) in probes.iter().enumerate().skip(1) {
            if coord_trigger_objs.contains(&obj_idx) {
                continue;
            }
            let Some(probe) = probe_opt else {
                continue;
            };
            if probe.is_pc || probe.npc_id.is_some() || probe.npc_pc_id.is_some() {
                continue;
            }
            let require_battle = probe.enemy_id.is_some();
            let f_init = obj_slot(ev, obj_idx, 0);
            let Some((i_start, i_end)) = fn_range(ev, &fn_starts, f_init) else {
                continue;
            };
            let Some(post_start) = find_post_init_start(ev, i_start, i_end) else {
                continue;
            };
            if !is_controller_post_cutscene(ev, post_start, i_end, coord_vars, require_battle) {
                continue;
            }
            let actor_id = format!("obj_{obj_idx:02}");
            let is_spawned = guaranteed_actors.contains(&obj_idx);
            let actor_enemy = probe.enemy_id.map(|eid| format!("enemy_{eid:03}"));
            let mut ctrl_calls = MAX_INLINED_CALLS_PER_HANDLER;
            let mut ctrl_stack = BTreeSet::from([(obj_idx, i_start)]);
            let mut ctrl_state = DecompileState {
                root_obj_idx: is_spawned.then_some(obj_idx),
                actor_target: if is_spawned {
                    ActorTarget::Actor(&actor_id)
                } else {
                    ActorTarget::None
                },
                move_speed_subpx: None,
                str_table: init_str_table,
                indent_depth: 0,
                branch_depth: 0,
                scrolled: false,
                has_switch_reg: false,
                call_depth: 0,
                remaining_calls: &mut ctrl_calls,
                call_stack: &mut ctrl_stack,
                extra_spawns: Some(&mut extra_spawns),
                dropped_wake_ops: Some(&mut dropped_wake_ops),
                current_actor_enemy: actor_enemy.as_deref(),
                in_map_load_slot: false,
                copies: TileCopySink::new(&mut map_tile_copy_reqs, &mut tile_copy_audit),
            };
            let (ctrl_stmts, _) =
                decompile_slice_with_stop(&init_ctx, post_start, i_end, &mut ctrl_state);
            obj0_post.extend(ctrl_stmts);
        }

        let init_stmts = assemble_init_handler_audited(
            actor_inits,
            obj0_pre,
            obj0_slot1,
            obj0_post,
            &mut tile_copy_audit,
        );
        collect_referenced_flags(&init_stmts, &mut referenced_flags);
        let mut init_body = Vec::new();
        render_stmts(&init_stmts, 1, &mut init_body);

        if !map_tile_copy_reqs.is_empty() {
            tile_copy_reqs.insert(map.id.clone(), map_tile_copy_reqs);
        }

        if !init_body.is_empty() {
            handler_blocks.insert(("init", map.id.clone()), init_body);
        }

        if !handler_blocks.is_empty() {
            let source = render_script_source(&map.id, &handler_blocks);
            map.script = Some(map.id.clone());
            scripts.push(ExtractedScript {
                id: map.id.clone(),
                source,
            });
        }
    }

    for map in maps.iter_mut() {
        if let Some(new_spawns) = extra_spawns.remove(&map.id) {
            for (sid, spawn) in new_spawns {
                if !map.spawns.iter().any(|existing| existing.id == sid) {
                    map.spawns.push(spawn);
                }
            }
        }
    }

    Ok(ExtractedEvents {
        scripts,
        npc_indices: npc_indices.into_iter().collect(),
        actor_spawns,
        referenced_flags,
        tile_copy_reqs,
        tile_copy_audit,
        dropped_wake_ops,
    })
}

pub(crate) fn collect_fn_starts(ev: &[u8], n_objs: usize) -> Vec<usize> {
    let base = 1 + n_objs * OBJ_SLOT_TABLE_BYTES;
    let mut set = BTreeSet::new();
    for obj in 0..n_objs {
        for slot in 0..16 {
            let p = obj_slot(ev, obj, slot);
            if (base..ev.len()).contains(&p) {
                set.insert(p);
            }
        }
    }
    set.into_iter().collect()
}

fn find_default_string_table(ev: &[u8], fn_starts: &[usize]) -> Option<u32> {
    if fn_starts.is_empty() {
        return None;
    }
    let obj0_init = obj_slot(ev, 0, 0);
    if let Some((s, e)) = fn_range(ev, fn_starts, obj0_init)
        && let Some(tbl) = scan_string_table_in_slice(ev, s, e)
    {
        return Some(tbl);
    }
    for (i, &s) in fn_starts.iter().enumerate() {
        let e = fn_starts.get(i + 1).copied().unwrap_or(ev.len());
        if let Some(tbl) = scan_string_table_in_slice(ev, s, e) {
            return Some(tbl);
        }
    }
    None
}

pub(crate) fn scan_string_table_in_slice(ev: &[u8], start: usize, end: usize) -> Option<u32> {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if op == 0xB8 && ln >= 4 && (0xC0..=0xFF).contains(&ev[pos + 3]) {
            return Some(
                u32::from(ev[pos + 1])
                    | (u32::from(ev[pos + 2]) << 8)
                    | (u32::from(ev[pos + 3]) << 16),
            );
        }
        pos += ln;
    }
    None
}

fn prepend_polled_player_pos(
    stmts: &mut Vec<Stmt>,
    polled_coord_vars: Option<(u8, u8)>,
    bounds: LocInfo,
) {
    let Some((vx, vy)) = polled_coord_vars else {
        return;
    };
    if stmts.is_empty()
        || !(reads_local_before_write(stmts, vx) || reads_local_before_write(stmts, vy))
    {
        return;
    }
    let vx_name = rom_local_var_name(vx);
    let vy_name = rom_local_var_name(vy);
    let mut prefix = vec![Stmt::Leaf(LeafStmt::sync_state(
        format!("get_player_pos(\"{vx_name}\", \"{vy_name}\")"),
        Vec::new(),
        vec![StateKey::RomLocal(vx), StateKey::RomLocal(vy)],
        None,
    ))];
    push_cartridge_coord_offset(&mut prefix, vx, vy, bounds);
    stmts.splice(0..0, prefix);
}

fn render_script_source(
    map_id: &str,
    handlers: &BTreeMap<(&'static str, String), Vec<String>>,
) -> String {
    let mut lines = vec![format!("# Clean-room decompiled events for {map_id}")];
    for ((kind, target), body) in handlers {
        lines.push(String::new());
        lines.push(format!("handler {kind}(\"{target}\") {{"));
        lines.extend(body.iter().cloned());
        lines.push("}".to_string());
    }
    lines.push(String::new());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use pendulum_core::{ScriptHandlerKind, ScriptProgram};
    use pendulum_schema::{MapKind, MapLayer, MapSpawn, SpawnAnchor};

    use super::*;
    use crate::rom::HIROM_4MB_SIZE;
    use crate::test_lzss::wrap_lzss_literals;

    fn make_empty_map(id: &str, width: u16, height: u16) -> MapDef {
        MapDef {
            id: id.to_string(),
            name: id.to_string(),
            width,
            height,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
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
            layers: vec![MapLayer {
                name: "bg1".to_string(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: Default::default(),
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![],
            }],
            collision: vec![false; usize::from(width) * usize::from(height)],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 2,
                tile_y: 2,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        }
    }

    #[test]
    fn decompiles_actors_coordinates_conditionals_and_parses_via_core() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];

        // Location 0: ev_id=0, bounds=(10, 5)..(25, 18) -> 32x28 tiles of 8x8.
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[10, 5, 25, 18]);
        // Location 1: ev_id=1 (unpopulated), so it only serves as warp target.
        let loc1 = LOCATION_TABLE_OFFSET + LOCATION_STRIDE;
        rom_bytes[loc1 + 8..loc1 + 10].copy_from_slice(&1u16.to_le_bytes());

        // Build 4-object event buffer:
        // obj_00: map init (B8 0xF80000, EA 0x1E, 00)
        // obj_01: PC loader (57, 00) -> skipped as actor spawn
        // obj_02: NPC 3 at metatile (14, 9) -> tile (8, 8); activate has if-else + set_flag + give_item + move + camera_scroll + wait + play_sfx + add_party + warp
        // obj_03: non-sprite trigger at fixed8 (0x0C80, 0x0780) -> tile (5, 5); touch plays sfx and sets flag
        let n_objs = 4u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        // obj_00 init
        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0xEA, 0x1E, 0x00]);
        let o0_idle = ev.len();
        ev.push(0x00);

        // obj_01 init (PC 0)
        let o1_init = ev.len();
        ev.extend_from_slice(&[0x57, 0x00]);

        // obj_02 init (NPC 3 at metatile 14, 9)
        let o2_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 14, 9, 0x00]);

        // obj_02 activate:
        // if flag("rom_7f0140_b1") { say(dlg.f80000.001) } else { say(dlg.f80000.000); set_flag; give_item; face; move_actor; camera_scroll; wait; play_sfx; add_party; warp }
        let o2_act = ev.len();
        // then: BB 01 (2B) + 10 else_len (2B) = 4B; 0x16 target = 4 + 1 (rel byte) + 4 = 5 (rel = 0x05)
        let then_bytes: [u8; 2] = [0xBB, 0x01];
        let else_bytes: [u8; 27] = [
            0xBB, 0x00, // say(000)
            0x65, 0x81, 0x40, // set rom_7f0140_b1 = true
            0xCA, 0x02, // give_item("item_002", 1)
            0x1B, // face_actor("obj_02", "left")
            0x96, 15, 10, // move_actor("obj_02", 10, 10)
            0xE7, 16, 11, // camera_scroll(12, 12)
            0xAD, 12, // wait(12)
            0xE8, 0x05, // play_sfx("sfx_05")
            0xD0, 0x01, // add_party("pc_1")
            0xE0, 0x01, 0x00, 0x02, 0x02, // warp("loc_001", "default")
            0x00, // return
            0x00,
        ];
        // Wait: else_bytes terminates with 0x00 return (1B), jump target of 0x10 must equal else_end (excluding trailing or including one 0x00):
        let else_len = (else_bytes.len() - 1) as u8; // land on final 0x00 (depth 0 stops cleanly!)
        // rel for 0x10 (at jump_pos + 1): jumps over else_len bytes + 1 byte for jump operand itself
        ev.extend_from_slice(&[0x16, 0x40, 0x02, 0x86, 0x05]);
        ev.extend_from_slice(&then_bytes);
        ev.extend_from_slice(&[0x10, 1 + else_len]);
        ev.extend_from_slice(&else_bytes);

        // obj_03 init: fixed8 (0x0C80, 0x0780) => hi=(12,7), lo>=0x80 => tile ((12-10)*2+1, (7-5)*2+1) = (5, 5)
        let o3_init = ev.len();
        ev.extend_from_slice(&[0x8D, 0x80, 12, 0x80, 7, 0x00]);
        let o3_touch = ev.len();
        ev.extend_from_slice(&[0xE8, 0x09, 0x00]);

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        for slot in 1..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }
        set_slot(&mut ev, 2, 0, o2_init);
        set_slot(&mut ev, 2, 1, o2_act);
        for slot in 2..16 {
            set_slot(&mut ev, 2, slot, o2_init);
        }
        set_slot(&mut ev, 3, 0, o3_init);
        set_slot(&mut ev, 3, 1, o3_init);
        set_slot(&mut ev, 3, 2, o3_touch);
        for slot in 3..16 {
            set_slot(&mut ev, 3, slot, o3_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");

        let mut dialogue_entries = BTreeMap::new();
        for key in ["dlg.f80000.000", "dlg.f80000.001"] {
            dialogue_entries.insert(
                key.to_string(),
                DialogueEntry {
                    speaker: None,
                    portrait: None,
                    lines: vec![key.to_string()],
                },
            );
        }
        let mut dialogue_tables = BTreeMap::new();
        dialogue_tables.insert("bank_f80000".to_string(), dialogue_entries);

        let mut maps = vec![
            make_empty_map("loc_000", 32, 28),
            make_empty_map("loc_001", 16, 16),
        ];

        let extracted =
            extract_location_events(&rom, &mut maps, &dialogue_tables).expect("extract events");

        assert_eq!(extracted.npc_indices, vec![3]);
        assert_eq!(extracted.actor_spawns, 2);
        assert_eq!(maps[0].script.as_deref(), Some("loc_000"));
        assert_eq!(maps[0].actors.len(), 2);
        assert_eq!(maps[0].actors[0].id, "obj_02");
        assert_eq!(maps[0].actors[0].sprite, "npc_003");
        assert_eq!((maps[0].actors[0].tile_x, maps[0].actors[0].tile_y), (8, 8));
        assert!(maps[0].actors[0].solid);

        assert_eq!(maps[0].actors[1].id, "obj_03");
        assert_eq!(maps[0].actors[1].sprite, "trigger");
        assert_eq!((maps[0].actors[1].tile_x, maps[0].actors[1].tile_y), (5, 5));
        assert!(!maps[0].actors[1].solid);

        assert_eq!(extracted.scripts.len(), 1);
        // This map is cropped at metatile (10, 5). E7's target (16, 11)
        // becomes a scroll origin of (12, 12) in local eight-pixel tiles.
        assert!(
            extracted.scripts[0]
                .source
                .contains("camera_scroll(12, 12)")
        );
        let program =
            ScriptProgram::parse(&extracted.scripts[0].source).expect("decompiled script parses");
        assert!(
            program
                .handler(&ScriptHandlerKind::Init, "loc_000")
                .is_some()
        );
        assert!(
            program
                .handler(&ScriptHandlerKind::Activate, "obj_02")
                .is_some()
        );
        assert!(
            program
                .handler(&ScriptHandlerKind::Touch, "obj_03")
                .is_some()
        );
        assert!(
            extracted.scripts[0]
                .source
                .contains("warp(\"loc_001\", \"ev_4_4_up\")"),
            "{}",
            extracted.scripts[0].source
        );
        assert!(
            maps[1]
                .spawns
                .iter()
                .any(|s| s.id == "ev_4_4_up" && (s.tile_x, s.tile_y) == (4, 4) && s.facing == "up")
        );
        assert!(extracted.scripts[0].source.contains("else {"));
    }

    #[test]
    fn test_and_set_flag_names_match_for_low_and_high_banks() {
        assert_eq!(rom_test_flag_name(0x40, 0x02, 0x06), "rom_7f0040_b1");
        assert_eq!(rom_set_flag_name(0x01, 0x40), "rom_7f0040_b1");
        assert_eq!(rom_test_flag_name(0x40, 0x02, 0x86), "rom_7f0140_b1");
        assert_eq!(rom_set_flag_name(0x81, 0x40), "rom_7f0140_b1");
    }

    #[test]
    fn decompiles_choices_item_and_party_checks_and_executes_in_world_sim() {
        use pendulum_core::{GameDatabase, InputFrame, WorldSim};
        use pendulum_schema::{CharacterDef, CharacterStats, ItemDef, ItemKind};

        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);
        let loc1 = LOCATION_TABLE_OFFSET + LOCATION_STRIDE;
        rom_bytes[loc1 + 8..loc1 + 10].copy_from_slice(&1u16.to_le_bytes());

        // Event:
        // obj_00 init: B8 0xF80000, EA 0x1E, 00
        // obj_01 init: NPC 3 at metatile (2, 1) -> tile (4, 2), 00
        // obj_01 act:
        //   0xC0 0x00 0x06 (lines 1..2: "Use item", "Send Nadia")
        //   0x12 0x00 0x00 0x00 rel(opt0_len+2+1) -> opt0 then, opt1 else:
        //     opt0: 0xCF item_002 rel_if_missing(then: F8 heal_party + F4 02 + F0 03 + F2 + 91, else: D4 01) + 0x10 jump_past_opt1
        //     opt1: 0xD2 pc_1 rel_if_missing(then: EA 0xFF stop_music + DF warp loc_001, else: 90 show)
        //   0x00
        let n_objs = 2u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0xEA, 0x1E, 0x00]);
        let o0_idle = ev.len();
        ev.push(0x00);

        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 2, 1, 0x00]);

        let o1_act = ev.len();
        // opt0 body:
        // CF 02 rel(7): F8(1) F4 02(2) F0 03(2) F2(1) 91(1) => 7B + 10(2) => rel = 9; else: D4 01 (2B) => total opt0 = 3 + 7 + 2 + 2 = 14B
        let opt0: [u8; 14] = [
            0xCF, 0x02,
            0x0A, // if has_item("item_002") (jumps 1 + 7 + 2 = 10 over then + 0x10 0x03)
            0xF8, // heal_party()
            0xF4, 0x02, // screen_shake(3, 30)
            0xF0, 0x03, // fade_screen(100, 12)
            0xF2, // fade_screen(0, 15)
            0x91, // set_actor_visible("obj_01", false)
            0x10, 0x03, // skip 2B else (1 + 2 = 3)
            0xD3, 0x01, // add_party("pc_1")
        ];
        // opt1 body:
        // D2 01 rel(7): EA FF(2) DF loc_001(5) => 7B + 10(2) => rel = 10; else: 90 (1B) => total opt1 = 3 + 7 + 2 + 1 = 13B
        let opt1: [u8; 13] = [
            0xD2, 0x01, 0x0A, // if in_party("pc_1")
            0xEA, 0xFF, // stop_music()
            0xDF, 0x01, 0x00, 0x01, 0x01, // warp("loc_001", "default")
            0x10, 0x02, // skip 1B else
            0x90, // set_actor_visible("obj_01", true)
        ];

        ev.extend_from_slice(&[0xC0, 0x00, 0x06]); // lines[1]..=lines[2] (spec=(1<<2)|2 = 0x06)
        // 0x12 jump target lands right at start of opt1, so rel = 1 + opt0.len() + 2 (0x10 jmp) = 17
        ev.extend_from_slice(&[0x12, 0x00, 0x00, 0x00, (1 + opt0.len() + 2) as u8]);
        ev.extend_from_slice(&opt0);
        ev.extend_from_slice(&[0x10, (1 + opt1.len()) as u8]);
        ev.extend_from_slice(&opt1);
        ev.push(0x00);

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_act);
        for slot in 2..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");

        let mut dialogue_entries = BTreeMap::new();
        dialogue_entries.insert(
            "dlg.f80000.000".to_string(),
            DialogueEntry {
                speaker: Some("Oracle".to_string()),
                portrait: None,
                lines: vec![
                    "Pick an action:".to_string(),
                    "Use \"Relic\"".to_string(),
                    "Switch route".to_string(),
                ],
            },
        );
        let mut dialogue_tables = BTreeMap::new();
        dialogue_tables.insert("bank_f80000".to_string(), dialogue_entries);

        let mut maps = vec![
            make_empty_map("loc_000", 16, 16),
            make_empty_map("loc_001", 16, 16),
        ];

        let extracted =
            extract_location_events(&rom, &mut maps, &dialogue_tables).expect("extract events");
        let src = &extracted.scripts[0].source;
        assert!(src.contains("choice(\"dlg.f80000.000\") {"), "{src}");
        assert!(src.contains("option(\"Use 'Relic'\") {"), "{src}");
        assert!(src.contains("option(\"Switch route\") {"), "{src}");
        assert!(src.contains("if has_item(\"item_002\") {"), "{src}");
        assert!(src.contains("if in_party(\"pc_1\") {"), "{src}");
        assert!(src.contains("heal_party()"), "{src}");
        assert!(src.contains("screen_shake(3, 30)"), "{src}");
        assert!(src.contains("fade_screen(100, 12)"), "{src}");
        assert!(src.contains("fade_screen(0, 15)"), "{src}");
        assert!(src.contains("stop_music()"), "{src}");
        assert!(
            src.contains("set_actor_visible(\"obj_01\", false)"),
            "{src}"
        );
        assert!(src.contains("set_actor_visible(\"obj_01\", true)"), "{src}");

        let prog = ScriptProgram::parse(src).expect("extracted choice script parses");
        let mut characters = BTreeMap::new();
        for (id, name) in [("pc_0", "Lead"), ("pc_1", "Companion")] {
            characters.insert(
                id.to_string(),
                CharacterDef {
                    name: name.to_string(),
                    sprite: id.to_string(),
                    portrait: None,
                    level: 1,
                    base_stats: CharacterStats {
                        hp: 50,
                        mp: 10,
                        power: 8,
                        speed: 8,
                        magic: 5,
                        defense: 5,
                        magic_defense: 5,
                    },
                    hit: 0,
                    evade: 0,
                    starting_techs: Vec::new(),
                    learnable_techs: Vec::new(),
                    starting_equipment: Vec::new(),
                    growth: None,
                    exp_to_next: Vec::new(),
                },
            );
        }
        let mut items = BTreeMap::new();
        items.insert(
            "item_002".to_string(),
            ItemDef {
                name: "Relic".to_string(),
                kind: ItemKind::KeyItem,
                ..ItemDef::default()
            },
        );
        let mut scripts = BTreeMap::new();
        scripts.insert("loc_000".to_string(), prog);
        let mut map_map = BTreeMap::new();
        for m in maps {
            map_map.insert(m.id.clone(), m);
        }
        let dialogue_map = dialogue_tables["bank_f80000"].clone();
        let db = GameDatabase {
            pack_ids: vec!["synthetic".to_string()],
            entry_map: "loc_000".to_string(),
            entry_spawn: Some("default".to_string()),
            characters,
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items,
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: dialogue_map,
            maps: map_map,
            scripts,
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot extracted sim");
        assert_eq!(sim.active_music(), Some("track_1e"));
        // Walk up toward obj_01 at tile (4, 2) from default spawn (2, 2)? Walk right 1 step then confirm:
        for _ in 0..8 {
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        let choice = sim.active_choice().expect("choice prompt opens");
        assert_eq!(choice.options, vec!["Use 'Relic'", "Switch route"]);
        // Pick option 0 ("Use 'Relic'"); item_002 is absent so else branch runs add_party("pc_1").
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.party(), &["pc_0", "pc_1"]);

        // Re-activate and pick option 1 ("Switch route"): pc_1 is in party, stops music & warps to loc_001!
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            move_y: 1,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.current_map().id, "loc_001");
        assert_eq!(sim.active_music(), None);
    }

    #[test]
    fn field_rosters_need_unambiguous_positioned_actors_in_descending_order() {
        let bounds = LocInfo {
            ev_id: 0,
            x0: 0,
            y0: 0,
            x1: 7,
            y1: 7,
            width: 16,
            height: 16,
        };
        let probe = |bytes: &[u8]| Some(probe_object_init(bytes, 0, bytes.len(), bounds));
        let ordinary = |slot| probe(&[0x83, 4, slot, 0x8B, 2, 2]);
        let mut probes = [ordinary(3), ordinary(0x13), ordinary(10)];
        assert_eq!(
            field_candidates(&probes, None).as_deref(),
            Some(r#""obj_02", "enemy_004", 7, "obj_01", "enemy_004", 0"#)
        );
        assert_eq!(field_candidates(&probes, Some(&BTreeSet::new())), None);
        for unsupported in [
            ordinary(0x83),
            ordinary(2),
            ordinary(11),
            probe(&[0x83, 4, 3]),
            probe(&[0x83, 4, 3, 0x8B, 2, 2, 0x83]),
            probe(&[0x83, 4, 3, 0x83, 4, 5, 0x8B, 2, 2]),
        ] {
            probes[1] = unsupported;
            assert_eq!(field_candidates(&probes, None), None);
        }
    }

    #[test]
    fn reloads_in_any_callable_slot_prevent_static_actor_bindings() {
        let mut ev = vec![0; 1 + 2 * OBJ_SLOT_TABLE_BYTES];
        ev[0] = 2;
        let init = ev.len();
        ev.extend_from_slice(&[0x83, 4, 3, 0x00]);
        let reload = ev.len();
        ev.extend_from_slice(&[0x8B, 0x83, 0x7E, 0x83, 5, 6, 0x00]);
        for slot in 0..16 {
            let off = 1 + OBJ_SLOT_TABLE_BYTES + 2 * slot;
            ev[off..off + 2].copy_from_slice(&((init - 1) as u16).to_le_bytes());
        }
        for slot in [1, 2, 15] {
            let off = 1 + OBJ_SLOT_TABLE_BYTES + 2 * slot;
            ev[off..off + 2].copy_from_slice(&((reload - 1) as u16).to_le_bytes());
            let starts = collect_fn_starts(&ev, 2);
            assert!(has_dynamic_enemy(&ev, &starts, 2));
            assert!(!has_dynamic_enemy(&ev[..reload + 3], &starts, 2));
            ev[off..off + 2].copy_from_slice(&((init - 1) as u16).to_le_bytes());
        }
        ev.truncate(reload);
        ev.push(0x7E);
        assert!(has_dynamic_enemy(&ev, &[init], 2));
    }

    #[test]
    fn decompiles_economy_shop_battle_camera_and_negated_flag_opcodes() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);
        let loc1 = LOCATION_TABLE_OFFSET + LOCATION_STRIDE;
        rom_bytes[loc1 + 8..loc1 + 10].copy_from_slice(&1u16.to_le_bytes());

        let n_objs = 3u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0x00]);
        let o0_idle = ev.len();
        ev.push(0x00);

        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 2, 2, 0x00]);
        let o1_act = ev.len();
        ev.extend_from_slice(&[
            0xCB, 0x01, // take_item("item_001", 1)
            0xCD, 0x90, 0x01, // give_gold(400)
            0xCE, 0x32, 0x00, // take_gold(50)
            0xC8, 0x82, // open_shop("shop_02") (present in valid_shops -> kept)
            0xC8, 0x89, // open_shop("shop_09") (missing from valid_shops -> skipped)
            0xC8, 0x00, // open_party_switch() (must NOT open shop_00)
            0xD3, 0x00, // add_party("pc_0")
            0xD4, 0x00, // remove_party("pc_0")
            0xD8, 0x04, 0x20, // start_battle using map enemy actor (enemy_004)
            0x97, 3, 4, // move_player(6, 8)
            0xA7, 0x01, // face_player("down")
            0xE7, 1, 1, // camera_scroll(2, 2)
            0xD8, 0x01, 0x02, // collect the live actors
            0xE7, 1, 1, 0xE6, 0, 0, 0, 0, // camera_reset(30)
            0xD8, 0x03, 0x04, // no explicit scroll left
            0xE7, 1, 1, 0x16, 0x40, 0x00, 0x80, 0x06, // reset on just one path
            0xE6, 0, 0, 0, 0, 0xD8, 0x05, 0x06, 0xE7, 1, 1, 0x04, 4,
            3, // obj_02 function 3 resets the camera
            0xD8, 0x07, 0x08, 0xB5, 18, // wait(18)
            0x16, 0x40, 0x00, 0x80, 0x04, // if var("rom_7f0140", "==", 0)
            0xCD, 0x0A, 0x00, // give_gold(10)
            0x15, 0x04, 0x06, 0x00, 0x04, // if var_cmp("rom_7f02_04", "==", "rom_7f02_06")
            0xCD, 0x14, 0x00, // give_gold(20)
            0xDC, 0x01, 0x02, 0x02,
            0x03, // portal_effect(45) + warp("loc_001", "ev_4_6_down")
            0x00,
        ]);

        // obj_02: spawned enemy_004 on loc_000 (supplied to 0xD8 map battle).
        let o2_init = ev.len();
        ev.extend_from_slice(&[0x83, 0x04, 0x14, 0x8B, 4, 4, 0x00]);
        let reset = ev.len();
        ev.extend_from_slice(&[0xE6, 0, 0, 0, 0, 0x00]);

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_act);
        for slot in 2..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }
        for slot in 0..16 {
            set_slot(&mut ev, 2, slot, o2_init);
        }

        set_slot(&mut ev, 2, 3, reset);
        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);
        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");

        let mut maps = vec![
            make_empty_map("loc_000", 16, 16),
            make_empty_map("loc_001", 16, 16),
        ];
        let valid_items = BTreeSet::from(["item_001".to_string()]);
        let valid_shops = BTreeSet::from(["shop_00".to_string(), "shop_02".to_string()]);
        let valid_enemies = BTreeSet::from(["enemy_004".to_string()]);
        let valid_characters = BTreeSet::from(["pc_0".to_string()]);
        let ctx = EventContextTables {
            valid_items: Some(&valid_items),
            valid_shops: Some(&valid_shops),
            valid_enemies: Some(&valid_enemies),
            valid_characters: Some(&valid_characters),
        };

        let extracted =
            extract_location_events_with_context(&rom, &mut maps, &BTreeMap::new(), &ctx)
                .expect("extract extended events");
        let src = &extracted.scripts[0].source;
        assert!(src.contains("take_item(\"item_001\", 1)"), "{src}");
        assert!(src.contains("give_gold(400)"), "{src}");
        assert!(src.contains("take_gold(50)"), "{src}");
        assert!(src.contains("open_shop(\"shop_02\")"), "{src}");
        assert!(!src.contains("shop_09"), "{src}");
        assert!(!src.contains("open_shop(\"shop_00\")"), "{src}");
        assert!(src.contains("add_party(\"pc_0\")"), "{src}");
        assert!(src.contains("remove_party(\"pc_0\")"), "{src}");
        assert!(
            src.contains("start_battle(\"enc_loc_000_04_20\", \"enemy_004\")"),
            "{src}"
        );
        assert!(
            src.contains(r#"start_field_battle("enc_loc_000_01_02", "obj_02", "enemy_004", 1, removed_slots="rom_7f01ee")"#),
            "{src}"
        );
        assert!(
            src.contains(r#"start_battle("enc_loc_000_03_04", "enemy_004")"#),
            "{src}"
        );
        assert!(
            src.contains(r#"start_battle("enc_loc_000_05_06", "enemy_004")"#),
            "{src}"
        );
        assert!(
            src.contains(r#"start_battle("enc_loc_000_07_08", "enemy_004")"#),
            "{src}"
        );
        assert_eq!(src.matches("camera_reset(30)").count(), 3);
        assert!(src.contains("move_player(6, 8)"), "{src}");
        assert!(src.contains("face_player(\"down\")"), "{src}");
        assert!(src.contains("camera_reset(30)"), "{src}");
        assert!(src.contains("wait(18)"), "{src}");
        assert!(src.contains("if var(\"rom_7f0140\", \"==\", 0) {"), "{src}");
        assert!(
            src.contains("if var_cmp(\"rom_7f02_04\", \"==\", \"rom_7f02_06\") {"),
            "{src}"
        );
        assert!(src.contains("portal_effect(45)"), "{src}");
        assert!(src.contains("warp(\"loc_001\", \"ev_4_6_down\")"), "{src}");
        assert!(maps[1].spawns.iter().any(|s| s.id == "ev_4_6_down"
            && (s.tile_x, s.tile_y) == (4, 6)
            && s.facing == "down"));
        ScriptProgram::parse(src).expect("extended decompiled script parses via core");
    }

    #[test]
    fn skips_unsupported_conditional_branches_without_leaking_body() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let n_objs = 2u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0x00]);
        let o0_idle = ev.len();
        ev.push(0x00);

        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 2, 2, 0x00]);
        let o1_act = ev.len();
        ev.extend_from_slice(&[
            // Unsupported item_099 condition with 2-way branch (then=500g, else=600g).
            0xCF, 0x63, 0x06, // rel_target=6 -> target=pos+8
            0xCD, 0xF4, 0x01, // give_gold(500)
            0x10, 0x04, // skip else (3 bytes)
            0xCD, 0x58, 0x02, // give_gold(600)
            // Unsupported party pc_5 condition (then=700g).
            0xD2, 0x05, 0x04, // rel_target=4 -> target=pos+6
            0xCD, 0xBC, 0x02, // give_gold(700)
            // Supported multi-bit mask condition (then=800g) MUST decode via var().
            0x16, 0x40, 0x03, 0x86, 0x04, // rel_target=4 -> target=pos+8
            0xCD, 0x20, 0x03, // give_gold(800)
            // Unsupported 0x1A condition (then=900g) MUST skip body cleanly.
            0x1A, 0x01, 0x04, // rel_target=4 -> target=pos+6
            0xCD, 0x84, 0x03, // give_gold(900)
            // Unsupported invalid compare operator nibble (then=950g) MUST skip body cleanly.
            0x16, 0x40, 0x01, 0x0F, 0x04, // invalid cmp op 0x0F -> skip
            0xCD, 0xB6, 0x03, // give_gold(950)
            // Unconditional tail that MUST still decompile.
            0xCD, 0x19, 0x00, // give_gold(25)
            0x00,
        ]);

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_act);
        for slot in 2..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);
        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");

        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let valid_items = BTreeSet::from(["item_001".to_string()]);
        let valid_characters = BTreeSet::from(["pc_0".to_string()]);
        let ctx = EventContextTables {
            valid_items: Some(&valid_items),
            valid_shops: None,
            valid_enemies: None,
            valid_characters: Some(&valid_characters),
        };

        let extracted =
            extract_location_events_with_context(&rom, &mut maps, &BTreeMap::new(), &ctx)
                .expect("extract events");
        let src = &extracted.scripts[0].source;
        assert!(src.contains("give_gold(25)"), "{src}");
        assert!(src.contains("if var(\"rom_7f0140\", \"&\", 3) {"), "{src}");
        assert!(src.contains("give_gold(800)"), "{src}");
        assert!(!src.contains("give_gold(500)"), "{src}");
        assert!(!src.contains("give_gold(600)"), "{src}");
        assert!(!src.contains("give_gold(700)"), "{src}");
        assert!(!src.contains("give_gold(900)"), "{src}");
        assert!(!src.contains("give_gold(950)"), "{src}");
        ScriptProgram::parse(src).expect("filtered decompiled script parses via core");
    }

    #[test]
    fn skips_out_of_bounds_actors_and_script_coords_when_map_is_clamped() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);
        // Unclamped ROM bounds cover 8x8 metatiles (16x16 tiles), while the map below is clamped
        // to 4x4 metatiles (8x8 tiles).
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let n_objs = 4u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0x00]);
        let o0_idle = ev.len();
        ev.push(0x00);

        // obj_01: in-bounds NPC 3 at metatile (1, 1) -> tile (2, 2); activate mixes out-of-bounds
        // and in-bounds movement/camera opcodes.
        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 1, 1, 0x00]);
        let o1_act = ev.len();
        ev.extend_from_slice(&[
            0x96, 5, 2, // move_actor to out-of-bounds tile (10, 4) -> skip
            0x97, 2, 5, // move_player to out-of-bounds tile (4, 10) -> skip
            0xE7, 6, 6, // camera_scroll to out-of-bounds tile (12, 12) -> skip
            0x96, 3, 2, // move_actor("obj_01", 6, 4) -> keep
            0x97, 2, 3, // move_player(4, 6) -> keep
            0xE7, 1, 2, // camera_scroll(2, 4) -> keep
            0x00,
        ]);

        // obj_02: out-of-bounds 0x8B NPC 4 at metatile (5, 2) -> skip
        let o2_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x04, 0x8B, 5, 2, 0x00]);

        // obj_03: out-of-bounds 0x8D NPC 5 at fixed8 (0x0500, 0x0200) -> skip (no clamping!)
        let o3_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x05, 0x8D, 0x00, 5, 0x00, 2, 0x00]);

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_act);
        for slot in 2..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }
        for slot in 0..16 {
            set_slot(&mut ev, 2, slot, o2_init);
            set_slot(&mut ev, 3, slot, o3_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);
        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");

        let mut maps = vec![make_empty_map("loc_000", 8, 8)];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");

        assert_eq!(maps[0].actors.len(), 1);
        assert_eq!(maps[0].actors[0].id, "obj_01");
        assert_eq!(extracted.npc_indices, vec![3]);
        assert!(
            maps[0]
                .actors
                .iter()
                .all(|a| a.tile_x < maps[0].width && a.tile_y < maps[0].height)
        );

        assert_eq!(extracted.scripts.len(), 1);
        let src = &extracted.scripts[0].source;
        assert!(src.contains("move_actor(\"obj_01\", 6, 4)"), "{src}");
        assert!(src.contains("move_player(4, 6)"), "{src}");
        assert!(src.contains("camera_scroll(2, 4)"), "{src}");
        assert!(!src.contains("(10,"), "{src}");
        assert!(!src.contains("10, 4"), "{src}");
        assert!(!src.contains("4, 10"), "{src}");
        assert!(!src.contains("12, 12"), "{src}");
        assert!(!src.contains("obj_02"), "{src}");
        assert!(!src.contains("obj_03"), "{src}");
        ScriptProgram::parse(src).expect("clamped decompiled script parses via core");
    }

    #[test]
    fn loc_info_rejects_zero_and_odd_overflow_tiles() {
        let mut zero_w = LocInfo {
            ev_id: 0,
            x0: 0,
            y0: 0,
            x1: 4,
            y1: 4,
            width: 10,
            height: 10,
        };
        zero_w.clamp_to_map(0, 8);
        assert_eq!(zero_w.metatile_to_tile(0, 0), None);
        assert_eq!(zero_w.fixed8_to_tile(0x00, 0, 0x00, 0), None);

        let mut odd = LocInfo {
            ev_id: 0,
            x0: 0,
            y0: 0,
            x1: 7,
            y1: 7,
            width: 16,
            height: 16,
        };
        odd.clamp_to_map(5, 6);
        assert_eq!((odd.x1, odd.y1), (2, 2));
        assert_eq!(odd.metatile_to_tile(2, 2), Some((4, 4)));
        assert_eq!(odd.metatile_to_tile(3, 0), None);
        assert_eq!(odd.fixed8_to_tile(0x00, 2, 0x80, 2), Some((4, 5)));
        assert_eq!(odd.fixed8_to_tile(0x80, 2, 0x00, 2), None);
    }

    #[test]
    fn decompiles_uncropped_high_bit_location_and_overworld_warps() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0x80, 0, 0, 0]);

        let n_objs = 2u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0x00]);
        let o0_idle = ev.len();
        ev.push(0x00);

        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 2, 1, 0x00]);
        let o1_act = ev.len();
        ev.extend_from_slice(&[
            0x96, 4, 3, // move_actor("obj_01", 8, 6)
            0xE0, 0xF0, 0x01, 0x04, 0x04, // warp("ow_00", "default")
            0x00,
        ]);

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_act);
        for slot in 2..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);
        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");

        let mut ow_map = make_empty_map("ow_00", 192, 128);
        ow_map.kind = MapKind::Overworld;
        let mut maps = vec![make_empty_map("loc_000", 16, 16), ow_map];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");

        assert_eq!(maps[0].actors.len(), 1);
        assert_eq!((maps[0].actors[0].tile_x, maps[0].actors[0].tile_y), (4, 2));
        let src = &extracted.scripts[0].source;
        assert!(src.contains("move_actor(\"obj_01\", 8, 6)"), "{src}");
        assert!(src.contains("warp(\"ow_00\", \"ev_4_4_up\")"), "{src}");
        assert!(
            maps[1]
                .spawns
                .iter()
                .any(|s| s.id == "ev_4_4_up" && (s.tile_x, s.tile_y) == (4, 4) && s.facing == "up")
        );
        if OVERWORLD_MAP_COUNT > 0 {
            ScriptProgram::parse(src).expect("uncropped script parses");
        }
    }

    #[test]
    fn decompiles_f1_variable_length_color_fades_without_stream_desync() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let n_objs = 2u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0x00]);
        let o0_idle = ev.len();
        ev.push(0x00);

        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 2, 2, 0x00]);
        let o1_act = ev.len();
        ev.extend_from_slice(&[
            0xF1, 0x00, // 2-byte reset -> fade_screen(0, 15)
            0xE8, 0x05, // play_sfx("sfx_05") (verifies no stream desync after 0xF1 0x00)
            0xF1, 0xFF,
            0x02, // additive full white flash -> fade_screen(100, 8, 255, 255, 255)
            0xF1, 0x8F, 0x82, // subtractive tint -> fade_screen(48, 8, 0, 0, 0)
            0xF1, 0xE0, 0x01, // 0 intensity channel clear -> fade_screen(0, 4)
            0x00,
        ]);

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_act);
        for slot in 2..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);
        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");

        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");

        let src = &extracted.scripts[0].source;
        assert!(src.contains("fade_screen(0, 15)"), "{src}");
        assert!(src.contains("play_sfx(\"sfx_05\")"), "{src}");
        assert!(src.contains("fade_screen(100, 8, 255, 255, 255)"), "{src}");
        assert!(src.contains("fade_screen(48, 8, 0, 0, 0)"), "{src}");
        assert!(src.contains("fade_screen(0, 4)"), "{src}");
        ScriptProgram::parse(src).expect("0xF1 color fade script parses cleanly");
    }

    #[test]
    fn decompiles_cross_object_visibility_positioning_and_subroutine_inlining() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        // Objects:
        // obj_00: map init (EC 11 03 song 3, EC 14 07 song 7) + controller slot 3 helper
        // obj_01: PC object (57) with slot 3 helper (96 move_player + 1B face_player) + mutual cycle with obj_04
        // obj_02: spawned NPC 3 with activate handler calling 0x7C/0x7D, 0x8B, 0x8D, 0xA0, if->0x04(obj_03), 0x02(obj_01), 0x03(obj_00), 0x02(obj_04)
        // obj_03: spawned NPC 4 with slot 3 helper (moves self to (8, 8) then returns 0x00)
        // obj_04: unspawned trigger/helper whose slot 3 calls obj_01 slot 4 and obj_01 slot 4 calls back (cycle test)
        let n_objs = 5u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[
            0xB8, 0x00, 0x00, 0xF8, // str table
            0xEC, 0x11, 0x03, 0x00, // play_music("track_03")
            0xEC, 0x14, 0x07, 0x00, // play_music("track_07")
            0x00,
        ]);
        let o0_slot3 = ev.len();
        ev.extend_from_slice(&[
            0x65, 0x02, 0x20, // set_flag("rom_7f0020_b2", true)
            0x91, // actor-local on ActorTarget::None controller -> skipped!
            0x96, 1, 1, // move on ActorTarget::None controller -> skipped!
            0x00,
        ]);

        let o1_init = ev.len();
        ev.extend_from_slice(&[0x57, 0x00]); // PC
        let o1_slot3 = ev.len();
        ev.extend_from_slice(&[
            0x96, 3, 4,    // move_player(6, 8)
            0x1B, // face_player("left")
            0x00,
        ]);
        let o1_slot4 = ev.len();
        ev.extend_from_slice(&[
            0xE8, 0x12, // play_sfx("sfx_12")
            0x04, 0x08, 0x03, // mutual recursion back to obj_04 slot 3 (cycle-guarded!)
            0x00,
        ]);

        let o2_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 2, 2, 0x00]);
        let o2_act = ev.len();
        ev.extend_from_slice(&[
            0x7D, 0x06, // set_actor_visible("obj_03", false)
            0x7C, 0x08, // unspawned obj_04 -> skipped!
            0x8B, 3, 3, // move_actor("obj_02", 6, 6, 256)
            0x8B, 0xFF, 0xFF, // out-of-bounds sentinel -> skipped!
            0x8D, 0x80, 4, 0x00, 5, // move_actor("obj_02", 9, 10, 256)
            0xA0, 5, 6, // move_actor("obj_02", 10, 12)
            // if flag("rom_7f0020_b2") { call obj_03 slot 3 } (callee ends with 0x00; outer tail still runs!)
            0x16, 0x20, 0x04, 0x06, 0x04, // skip 3-byte call on false
            0x04, 0x06, 0x03, // call obj_03 slot 3 (obj_03 = 3 -> 0x06)
            0x02, 0x02, 0x03, // call obj_01 slot 3 (PC = 1 -> 0x02)
            0x03, 0x00, 0x03, // call obj_00 slot 3 (controller = 0 -> 0x00)
            0x02, 0x08,
            0x03, // call obj_04 slot 3 -> mutual recursion test (obj_04 = 4 -> 0x08)
            0xE8, 0x21, // play_sfx("sfx_21") (must still run after if->call callee's 0x00!)
            0x00,
        ]);

        let o3_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x04, 0x8B, 4, 4, 0x00]);
        let o3_slot3 = ev.len();
        ev.extend_from_slice(&[
            0x96, 4, 4, // move_actor("obj_03", 8, 8)
            0x7C, 0x06, // set_actor_visible("obj_03", true)
            0x00,
        ]);

        let o4_init = ev.len();
        ev.push(0x00); // unspawned controller
        let o4_slot3 = ev.len();
        ev.extend_from_slice(&[
            0x04, 0x02, 0x04, // call obj_01 slot 4 -> calls back into o4_slot3
            0x00,
        ]);

        set_slot(&mut ev, 0, 0, o0_init);
        set_slot(&mut ev, 0, 3, o0_slot3);
        for slot in 1..16 {
            if slot != 3 {
                set_slot(&mut ev, 0, slot, o0_init);
            }
        }
        for slot in 0..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }
        set_slot(&mut ev, 1, 3, o1_slot3);
        set_slot(&mut ev, 1, 4, o1_slot4);

        for slot in 0..16 {
            set_slot(&mut ev, 2, slot, o2_init);
        }
        set_slot(&mut ev, 2, 1, o2_act);

        for slot in 0..16 {
            set_slot(&mut ev, 3, slot, o3_init);
        }
        set_slot(&mut ev, 3, 3, o3_slot3);

        for slot in 0..16 {
            set_slot(&mut ev, 4, slot, o4_init);
        }
        set_slot(&mut ev, 4, 3, o4_slot3);

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);
        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");

        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");

        let src = &extracted.scripts[0].source;
        assert!(src.contains("play_music(\"track_03\")"), "{src}");
        assert!(src.contains("play_music(\"track_07\")"), "{src}");
        assert!(
            src.contains("set_actor_visible(\"obj_03\", false)"),
            "{src}"
        );
        assert!(src.contains("set_actor_visible(\"obj_03\", true)"), "{src}");
        assert!(!src.contains("obj_04"), "{src}");
        assert!(!src.contains("obj_00"), "{src}");
        assert!(src.contains("move_actor(\"obj_02\", 6, 6, 256)"), "{src}");
        assert!(src.contains("move_actor(\"obj_02\", 9, 10, 256)"), "{src}");
        assert!(src.contains("move_actor(\"obj_02\", 10, 12)"), "{src}");
        assert!(src.contains("    move_actor(\"obj_03\", 8, 8)"), "{src}");
        assert!(src.contains("move_player(6, 8)"), "{src}");
        assert!(src.contains("face_player(\"left\")"), "{src}");
        assert!(src.contains("set_flag(\"rom_7f0020_b2\", true)"), "{src}");
        assert!(src.contains("play_sfx(\"sfx_12\")"), "{src}");
        assert!(src.contains("play_sfx(\"sfx_21\")"), "{src}");
        assert!(!src.contains("65535"), "{src}");
        assert!(extracted.referenced_flags.contains("rom_7f0020_b2"));
        ScriptProgram::parse(src).expect("inlined cross-object script parses cleanly");
    }

    #[test]
    fn ordered_event_comparisons_keep_the_variable_on_the_left() {
        use crate::events_mem::decode_branch_opcode;

        for (mode, symbol) in [(2, ">"), (3, "<"), (4, ">="), (5, "<=")] {
            let byte = [0x12, 4, 9, mode, 1];
            let word = [0x13, 4, 9, 1, mode, 1];
            let locals = [0x14, 4, 6, mode, 1];
            let words = [0x15, 4, 6, mode, 1];
            let bank = [0x16, 4, 9, 0x80 | mode, 1];
            let condition = |ev: &[u8]| {
                decode_branch_opcode(ev, 0, op_len(ev, 0, ev.len()), ev.len())
                    .unwrap()
                    .cond
                    .unwrap()
                    .render()
            };
            assert_eq!(
                condition(&byte),
                format!(r#"var("rom_7f02_04", "{symbol}", 9)"#)
            );
            assert_eq!(
                condition(&word),
                format!(r#"var("rom_7f02_04", "{symbol}", 265)"#)
            );
            for ev in [locals, words] {
                assert_eq!(
                    condition(&ev),
                    format!(r#"var_cmp("rom_7f02_04", "{symbol}", "rom_7f02_06")"#)
                );
            }
            assert_eq!(
                condition(&bank),
                format!(r#"var("rom_7f0104", "{symbol}", 9)"#)
            );
        }
    }

    #[test]
    fn decompiles_storyline_and_memory_opcodes_and_runs_in_world_sim() {
        use pendulum_core::{GameDatabase, InputFrame, WorldSim};
        use pendulum_schema::{CharacterDef, CharacterStats};

        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let n_objs = 2u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0x00]);
        let o0_idle = ev.len();
        ev.push(0x00);

        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 2, 1, 0x00]); // tile (4, 2)
        let o1_act = ev.len();
        // When storyline < 10:
        //   set storyline = 10 (0x5A 0x0A)
        //   set local 0x04 = 5 (0x4F 0x05 0x04)
        //   add local 0x04 += 2 (0x5B 0x02 0x04) -> 7
        //   inc local 0x04 (0x71 0x04) -> 8
        //   dec local 0x04 (0x73 0x04) -> 7
        //   set_bits local 0x06 |= bit 0 + bit 2 (0x63 0x00 0x06, 0x63 0x02 0x06 -> 5)
        //   clear_bits local 0x06 &= !bit 0 (0x64 0x00 0x06 -> 4)
        //   copy local 0x04 -> global 0x7F0040 (0x58 0x04 0x40 0x00) -> sets bits 0,1,2 on rom_7f0040!
        //   set global 0x7F0050 = 18 (0x56 0x12 0x50 0x00)
        //   24-bit global set: 0x4A 0x51 0x01 0x7F 0x09 -> rom_7f0151 = 9
        //   set local 0x08 = 1 (0x75 0x08), reset local 0x0A = 0 (0x77 0x0A)
        //   give_gold(100)
        // Else (on second activation, storyline >= 10):
        //   if local 0x04 == 7 (0x12 0x04 0x07 0x00 rel) -> give_gold(250)
        let then_body: Vec<u8> = vec![
            0x5A, 0x0A, // set_var("rom_7f0000", 10)
            0x4F, 0x05, 0x04, // set_var("rom_7f02_04", 5)
            0x5B, 0x02, 0x04, // add_var("rom_7f02_04", 2) -> 7
            0x71, 0x04, // add_var("rom_7f02_04", 1) -> 8
            0x73, 0x04, // sub_var("rom_7f02_04", 1) -> 7
            0x63, 0x00, 0x06, // set_bits("rom_7f02_06", 1)
            0x63, 0x02, 0x06, // set_bits("rom_7f02_06", 4) -> 5
            0x64, 0x00, 0x06, // clear_bits("rom_7f02_06", 1) -> 4
            0x58, 0x04, 0x40, 0x00, // copy_var("rom_7f0040", "rom_7f02_04")
            0x56, 0x12, 0x50, 0x00, // set_var("rom_7f0050", 18)
            0x4A, 0x51, 0x01, 0x7F, 0x09, // set_var("rom_7f0151", 9)
            0x75, 0x08, // set_var("rom_7f02_08", 1)
            0x77, 0x0A, // set_var("rom_7f02_0a", 0)
            0x16, 0x51, 10, 0x83, 4, // if the high-bank byte is below 10
            0x4F, 1, 0x0C, // set local 0x0C to 1
            0x16, 0x51, 10, 0x84, 4, // if it is at least 10
            0x4F, 2, 0x0C, // set local 0x0C to 2
            0xCD, 0x64, 0x00, // give_gold(100)
        ];
        let else_body: Vec<u8> = vec![
            0x12, 0x04, 0x07, 0x00, 0x04, // if var("rom_7f02_04", "==", 7)
            0xCD, 0xFA, 0x00, // give_gold(250)
        ];
        ev.extend_from_slice(&[0x18, 0x0A, (1 + then_body.len() + 2) as u8]);
        ev.extend_from_slice(&then_body);
        ev.extend_from_slice(&[0x10, (1 + else_body.len()) as u8]);
        ev.extend_from_slice(&else_body);
        ev.push(0x00);

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_act);
        for slot in 2..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);
        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");

        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");
        let src = &extracted.scripts[0].source;
        assert!(src.contains("if var(\"rom_7f0000\", \"<\", 10) {"), "{src}");
        assert!(src.contains("set_var(\"rom_7f0000\", 10)"), "{src}");
        assert!(
            src.contains("copy_var(\"rom_7f0040\", \"rom_7f02_04\")"),
            "{src}"
        );
        assert!(src.contains("set_var(\"rom_7f0151\", 9)"), "{src}");

        let prog = ScriptProgram::parse(src).expect("memory script parses");
        let mut characters = BTreeMap::new();
        characters.insert(
            "pc_0".to_string(),
            CharacterDef {
                name: "Lead".to_string(),
                sprite: "pc_0".to_string(),
                portrait: None,
                level: 1,
                base_stats: CharacterStats {
                    hp: 50,
                    mp: 10,
                    power: 8,
                    speed: 8,
                    magic: 5,
                    defense: 5,
                    magic_defense: 5,
                },
                hit: 0,
                evade: 0,
                starting_techs: Vec::new(),
                learnable_techs: Vec::new(),
                starting_equipment: Vec::new(),
                growth: None,
                exp_to_next: Vec::new(),
            },
        );
        let mut scripts = BTreeMap::new();
        scripts.insert("loc_000".to_string(), prog);
        let mut map_map = BTreeMap::new();
        for m in maps {
            map_map.insert(m.id.clone(), m);
        }
        let db = GameDatabase {
            pack_ids: vec!["synthetic".to_string()],
            entry_map: "loc_000".to_string(),
            entry_spawn: Some("default".to_string()),
            characters,
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps: map_map,
            scripts,
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot memory sim");
        for _ in 0..8 {
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        // First activation: storyline < 10 -> advances storyline, computes vars, adds 100g.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.var("rom_7f0000"), 10);
        assert_eq!(sim.var("rom_7f02_04"), 7);
        assert_eq!(sim.var("rom_7f02_06"), 4);
        assert_eq!(sim.var("rom_7f0040"), 7);
        assert_eq!(sim.var("rom_7f0050"), 18);
        assert_eq!(sim.var("rom_7f0151"), 9);
        assert_eq!(sim.var("rom_7f02_08"), 1);
        assert_eq!(sim.var("rom_7f02_0a"), 0);
        assert_eq!(sim.var("rom_7f02_0c"), 1);
        assert!(sim.flag("rom_7f0040_b0"));
        assert!(sim.flag("rom_7f0040_b1"));
        assert!(sim.flag("rom_7f0040_b2"));
        assert!(!sim.flag("rom_7f0040_b3"));
        assert_eq!(sim.gold(), 100);

        // Second activation: storyline == 10 (>= 10) -> takes else branch and checks local == 7 (+250g).
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.gold(), 350);
    }

    #[test]
    fn decompiles_conditional_actor_init_obj00_cutscene_and_pc_subroutines_in_world_sim() {
        use pendulum_core::{Direction, GameDatabase, InputFrame, WorldSim};
        use pendulum_schema::{CharacterDef, CharacterStats};

        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        // Objects:
        // obj_00: map init (pre-0x00 play_music + post-0x00 storyline-gated cutscene calling PC slot 3 + 0xD9 move_player + advance storyline)
        // obj_01: PC 0 (0x57) with slot 3 subroutine (0xE8 sfx + 0x1D face right)
        // obj_02: NPC 3 with early-return guard `if storyline < 16 { return }` before spawning at (5, 2)
        // obj_03: NPC 4 at (2, 1) facing left (`0x1B`), conditionally removed via `0x0A` when flag `rom_7f0020_b0` is set,
        //         and whose activate handler advances storyline to 16, sets the flag, hides itself via `0x0A 0x06`,
        //         and warps back to loc_000 at metatile (1, 1) -> tile (2, 2) facing up.
        let n_objs = 4u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        // obj_00 init:
        //   B8 00 00 F8
        //   EA 1E
        //   00            <-- end of pre-init
        //   18 05 0D      <-- if storyline < 5 { 5A 05; 05 00 03; D9 01 01 00 00 00 00 } (2+3+7=12 => rel=13)
        //   5A 05         <-- storyline = 5
        //   05 00 03      <-- call PC 0 slot 3
        //   D9 01 01 00 00 00 00 <-- move_player(2, 2)
        //   00
        let o0_init = ev.len();
        ev.extend_from_slice(&[
            0xB8, 0x00, 0x00, 0xF8, // str table
            0xEA, 0x1E, // play_music("track_1e")
            0x00, // end of startup phase; post-return cutscene follows
            0x18, 0x05, 0x0D, // if storyline < 5 (rel = 1 + 2 + 3 + 7 = 13)
            0x5A, 0x05, // set_var("rom_7f0000", 5)
            0x05, 0x00, 0x03, // call PC 0 (obj_01) slot 3
            0xD9, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, // move_player(2, 2)
            0x00,
        ]);
        let o0_idle = ev.len();
        ev.push(0x00);

        // obj_01: PC 0
        let o1_init = ev.len();
        ev.extend_from_slice(&[0x57, 0x00]);
        let o1_slot3 = ev.len();
        ev.extend_from_slice(&[
            0xE8, 0x07, // play_sfx("sfx_07")
            0x1D, // face_player("right")
            0x00,
        ]);

        // obj_02: NPC 3 gated by `if storyline < 16 { 0x00 }` before spawn!
        let o2_init = ev.len();
        ev.extend_from_slice(&[
            0x18, 0x10, 0x02, // if storyline < 16 { return } (rel = 1 + 1 = 2)
            0x00, // early return -> hidden!
            0x82, 0x03, 0x8B, 5, 2, 0x1B, // spawn facing left
            0x16, 0, 15, 2, 2,    // if storyline > 15
            0x1D, // face right
            0x00,
        ]);

        // obj_03: NPC 4 at metatile (2, 1) -> tile (4, 2), facing left (0x1B), removed when rom_7f0020_b0 set.
        let o3_init = ev.len();
        ev.extend_from_slice(&[
            0x82, 0x04, 0x8B, 2, 1, 0x1B, // face left
            0x16, 0x20, 0x01, 0x06, 0x03, // if flag("rom_7f0020_b0") { 0x0A 0x06 }
            0x0A, 0x06, // remove obj_03 (3 << 1 = 6)
            0x00,
        ]);
        let o3_act = ev.len();
        ev.extend_from_slice(&[
            0x5A, 0x10, // set_var("rom_7f0000", 16)
            0x65, 0x00, 0x20, // set_flag("rom_7f0020_b0", true)
            0x0A, 0x06, // set_actor_visible("obj_03", false)
            0xE0, 0x00, 0x00, 0x01, 0x01, // warp("loc_000", "ev_2_2_up") -> re-runs init!
            0x00,
        ]);

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        for slot in 0..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }
        set_slot(&mut ev, 1, 3, o1_slot3);
        for slot in 0..16 {
            set_slot(&mut ev, 2, slot, o2_init);
            set_slot(&mut ev, 3, slot, o3_init);
        }
        set_slot(&mut ev, 3, 1, o3_act);

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);
        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");

        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");
        let src = &extracted.scripts[0].source;
        assert!(src.contains("handler init(\"loc_000\") {"), "{src}");
        assert!(src.contains("play_music(\"track_1e\")"), "{src}");
        assert!(src.contains("if var(\"rom_7f0000\", \"<\", 5) {"), "{src}");
        assert!(src.contains("set_var(\"rom_7f0000\", 5)"), "{src}");
        assert!(src.contains("play_sfx(\"sfx_07\")"), "{src}");
        assert!(src.contains("face_player(\"right\")"), "{src}");
        assert!(src.contains("move_player(2, 2)"), "{src}");
        assert!(src.contains("face_actor(\"obj_03\", \"left\")"), "{src}");
        assert!(
            src.contains("set_actor_visible(\"obj_02\", false)"),
            "{src}"
        );
        assert!(
            src.contains("set_actor_visible(\"obj_03\", false)"),
            "{src}"
        );
        assert!(src.contains("warp(\"loc_000\", \"ev_2_2_up\")"), "{src}");
        assert!(!src.contains("obj_00"), "{src}");

        let prog = ScriptProgram::parse(src).expect("conditional init script parses");
        let mut characters = BTreeMap::new();
        characters.insert(
            "pc_0".to_string(),
            CharacterDef {
                name: "Lead".to_string(),
                sprite: "pc_0".to_string(),
                portrait: None,
                level: 1,
                base_stats: CharacterStats {
                    hp: 50,
                    mp: 10,
                    power: 8,
                    speed: 8,
                    magic: 5,
                    defense: 5,
                    magic_defense: 5,
                },
                hit: 0,
                evade: 0,
                starting_techs: Vec::new(),
                learnable_techs: Vec::new(),
                starting_equipment: Vec::new(),
                growth: None,
                exp_to_next: Vec::new(),
            },
        );
        let mut scripts = BTreeMap::new();
        scripts.insert("loc_000".to_string(), prog);
        let mut map_map = BTreeMap::new();
        for m in maps {
            map_map.insert(m.id.clone(), m);
        }
        let db = GameDatabase {
            pack_ids: vec!["synthetic".to_string()],
            entry_map: "loc_000".to_string(),
            entry_spawn: Some("default".to_string()),
            characters,
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps: map_map,
            scripts,
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot conditional init sim");
        let actor_by_id = |s: &WorldSim, id: &str| {
            s.actors()
                .iter()
                .find(|a| a.id == id)
                .unwrap_or_else(|| panic!("missing actor {id}"))
                .clone()
        };
        // Map init ran obj_00's post-return cutscene (storyline -> 5) and hid obj_02 (storyline < 16).
        assert_eq!(sim.var("rom_7f0000"), 5);
        assert_eq!(sim.active_music(), Some("track_1e"));
        assert!(!actor_by_id(&sim, "obj_02").visible);
        let obj03_before = actor_by_id(&sim, "obj_03");
        assert!(obj03_before.visible);
        assert_eq!(obj03_before.facing, Direction::Left);

        // Walk right toward obj_03 at (4, 2) and activate it -> sets storyline=16, flag=true, hides obj_03,
        // and warps back to loc_000 at ev_2_2_up, which re-runs init!
        for _ in 0..8 {
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.var("rom_7f0000"), 16);
        assert!(sim.flag("rom_7f0020_b0"));
        assert_eq!(sim.facing(), Direction::Up);
        // After map re-entry init: obj_02 is now visible (storyline >= 16), obj_03 remains hidden (flag set),
        // and obj_00's `< 5` intro cutscene did NOT overwrite storyline back to 5.
        assert!(actor_by_id(&sim, "obj_02").visible);
        assert_eq!(actor_by_id(&sim, "obj_02").facing, Direction::Right);
        assert!(!actor_by_id(&sim, "obj_03").visible);
    }

    #[test]
    fn scripted_warps_keep_centered_entries_even_at_the_world_boundary() {
        use crate::maps::OVERWORLD_LOC_BASE;

        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];

        // loc_000: ev_id=0, bounds (0,0)..(4,4)
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 4, 4]);
        // loc_001: ev_id=1 (unpopulated target)
        let loc1 = LOCATION_TABLE_OFFSET + LOCATION_STRIDE;
        rom_bytes[loc1 + 8..loc1 + 10].copy_from_slice(&1u16.to_le_bytes());

        // Event with 2 objects: obj_00 init runs two warps (indoor loc_001 + overworld ow_00).
        let n_objs = 2u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;
        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };
        let o0_init = ev.len();
        ev.push(0x00);
        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x01, 0x8B, 2, 2, 0x00]);
        let o1_act = ev.len();
        let ow_dst = (OVERWORLD_LOC_BASE as u16).to_le_bytes();
        // 0xE0 to loc_001 (2, 3) and 0xE0 to ow_00 (0, 0)
        ev.extend_from_slice(&[
            0xE0, 0x01, 0x00, 2, 3, // indoor warp -> (4, 6), Center
            0xE0, ow_dst[0], ow_dst[1], 0, 0, // A vertex here would straddle the edge.
            0x00,
        ]);
        set_slot(&mut ev, 0, 0, o0_init);
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_act);

        let ev_lz = wrap_lzss_literals(&ev);
        rom_bytes[0x3E_0000..0x3E_0000 + ev_lz.len()].copy_from_slice(&ev_lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xFE]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut ow_map = make_empty_map("ow_00", 32, 32);
        ow_map.kind = MapKind::Overworld;
        ow_map.collision.fill(true); // all cells start solid
        let mut maps = vec![
            make_empty_map("loc_000", 10, 10),
            make_empty_map("loc_001", 10, 10),
            ow_map,
        ];
        let dialogues = BTreeMap::new();
        extract_location_events_with_context(
            &rom,
            &mut maps,
            &dialogues,
            &EventContextTables::default(),
        )
        .expect("extract events");

        let indoor_spawn = maps[1]
            .spawns
            .iter()
            .find(|s| s.id == "ev_4_6_up")
            .expect("indoor event spawn");
        assert_eq!(indoor_spawn.anchor, SpawnAnchor::Center);

        let ow_spawn = maps[2]
            .spawns
            .iter()
            .find(|s| s.id == "ev_0_0_up")
            .expect("overworld event spawn");
        assert_eq!(ow_spawn.anchor, SpawnAnchor::Center);
        assert!(ow_spawn.fits(maps[2].width, maps[2].height));
    }

    #[test]
    fn preserves_obj00_hook_order_and_blocks_unrelated_slot1_effects() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];

        // loc_000 -> ev_id=0, bounds (4, 4)..=(11, 11) (16x16 tiles).
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[4, 4, 11, 11]);

        // loc_001 -> ev_id=1, unrelated map whose obj_00 slot 1 has NO 0xE4/0xE5.
        let loc1 = LOCATION_TABLE_OFFSET + LOCATION_STRIDE;
        rom_bytes[loc1 + 8..loc1 + 10].copy_from_slice(&1u16.to_le_bytes());
        rom_bytes[loc1 + 10..loc1 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        // Event 0:
        //   obj_00 slot 0: play_music("track_1e"), 0x00, if storyline < 5 { set_var("rom_7f0000", 5) }, 0x00
        //   obj_00 slot 1 ($C0:595C):
        //     local var setup 0x4F 0x01 0x04
        //     if var("rom_7f02_04", "==", 1) { 0xE4 (2,2)..=(3,3) -> (6,6) flags=0x2B (mask=11) }
        //     yielding/unrelated ops: 0xAD 0x10, 0xF1 0x00, 0xEA 0x05, 0x65 0x00 0x20 (all suppressed & audited)
        //     unsupported 0xE4 split-bank (flags=0x01) + inverted rect (sx1 < sx0) (both audited, not emitted)
        //     0x00
        //   obj_01: NPC at (6, 6); activate runs 0xE5 (6,6)..=(7,7) -> (2,2) flags=0x2B (mask=11)
        let mut ev0 = vec![0u8; 1 + 2 * OBJ_SLOT_TABLE_BYTES];
        ev0[0] = 2;
        let o0_init = ev0.len();
        ev0.extend_from_slice(&[
            0xEA, 0x1E, // pre_lines: play_music("track_1e")
            0x00, // end of pre_lines
            0x18, 0x05, 0x03, // post_lines: if storyline < 5 { set_var("rom_7f0000", 5) }
            0x5A, 0x05, 0x00,
        ]);
        let o0_slot1 = ev0.len();
        ev0.extend_from_slice(&[
            0x4F, 0x01, 0x04, // set_var("rom_7f02_04", 1)
            0x12, 0x04, 0x01, 0x00, 0x09, // if var("rom_7f02_04", "==", 1) (skip 8B 0xE4)
            0xE4, 2, 2, 3, 3, 6, 6, 0x2B, // copy_tiles(2, 2, 2, 2, 6, 6, 11)
            0xAD, 0x10, // wait -> suppressed & audited
            0xF1, 0x00, // fade_screen -> suppressed & audited
            0xEA, 0x05, // play_music -> suppressed & audited
            0x65, 0x00, 0x20, // global set_flag -> suppressed & audited
            0xE4, 0, 0, 1, 1, 2, 2, 0x01, // split-bank -> skipped & audited
            0xE4, 5, 1, 3, 2, 0, 0, 0x2B, // inverted rect -> skipped & audited
            0x00,
        ]);
        let o0_idle = ev0.len();
        ev0.push(0x00);
        let o1_init = ev0.len();
        ev0.extend_from_slice(&[0x82, 0x03, 0x8B, 6, 6, 0x00]);
        let o1_act = ev0.len();
        ev0.extend_from_slice(&[
            0xE5, 6, 6, 7, 7, 2, 2, 0x2B, // copy_tiles(6, 6, 2, 2, 2, 2, 11)
            0x00,
        ]);
        set_slot(&mut ev0, 0, 0, o0_init);
        set_slot(&mut ev0, 0, 1, o0_slot1);
        for slot in 2..16 {
            set_slot(&mut ev0, 0, slot, o0_idle);
        }
        for slot in 0..16 {
            set_slot(&mut ev0, 1, slot, o1_init);
        }
        set_slot(&mut ev0, 1, 1, o1_act);

        let lz0 = wrap_lzss_literals(&ev0);
        rom_bytes[0x37_0000..0x37_0000 + lz0.len()].copy_from_slice(&lz0);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        // Event 1 (loc_001): obj_00 slot 0 is empty, obj_00 slot 1 has ONLY unrelated effects.
        let mut ev1 = vec![0u8; 1 + OBJ_SLOT_TABLE_BYTES];
        ev1[0] = 1;
        let e1_init = ev1.len();
        ev1.push(0x00);
        let e1_slot1 = ev1.len();
        ev1.extend_from_slice(&[
            0x4F, 0x02, 0x04, // local var write without any copy_tiles
            0x16, 0x30, 0x02, 0x06, 0x05, // flag test without any copy_tiles
            0xEA, 0x07, // play_music
            0xAD, 0x08, // wait
            0xF1, 0xFF, 0x02, // fade_screen
            0x65, 0x01, 0x30, // set_flag("rom_7f0030_b1", true)
            0x00,
        ]);
        set_slot(&mut ev1, 0, 0, e1_init);
        set_slot(&mut ev1, 0, 1, e1_slot1);
        for slot in 2..16 {
            set_slot(&mut ev1, 0, slot, e1_init);
        }
        let lz1 = wrap_lzss_literals(&ev1);
        rom_bytes[0x37_2000..0x37_2000 + lz1.len()].copy_from_slice(&lz1);
        rom_bytes[EVENT_PTR_TABLE_OFFSET + 3..EVENT_PTR_TABLE_OFFSET + 6]
            .copy_from_slice(&[0x00, 0x20, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut maps = vec![
            make_empty_map("loc_000", 16, 16),
            make_empty_map("loc_001", 16, 16),
        ];

        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");

        // loc_001 must remain completely untouched (no blanket-enabled slot-1 effects or flag pollution).
        assert_eq!(maps[1].script, None);
        assert_eq!(extracted.scripts.len(), 1);
        assert!(!extracted.referenced_flags.contains("rom_7f0030_b1"));
        assert!(!extracted.referenced_flags.contains("rom_7f0020_b0"));
        assert!(!extracted.tile_copy_reqs.contains_key("loc_001"));

        // A whole-handler comparison also catches leaked waits, fades, music,
        // flags or copies in the wrong branch of the synchronous hook.
        use pendulum_core::{AppliedTileCopy, ScriptCondition, ScriptOp, VarCompareOp};
        let script = ScriptProgram::parse(&extracted.scripts[0].source).unwrap();
        let copy = |from, to| {
            ScriptOp::CopyTiles(AppliedTileCopy {
                src_x: from,
                src_y: from,
                width: 2,
                height: 2,
                dst_x: to,
                dst_y: to,
                mask: 11,
            })
        };
        let set = |name: &str, value| ScriptOp::SetVar {
            name: name.into(),
            value,
        };
        let when = |name: &str, op, value, action| ScriptOp::If {
            condition: ScriptCondition::Var {
                name: name.into(),
                op,
                value,
            },
            negated: false,
            then_ops: vec![action],
            else_ops: Vec::new(),
        };
        let init = [
            ScriptOp::PlayMusic {
                track_id: "track_1e".into(),
            },
            set("rom_7f02_04", 1),
            when("rom_7f02_04", VarCompareOp::Eq, 1, copy(2, 6)),
            when("rom_7f0000", VarCompareOp::Lt, 5, set("rom_7f0000", 5)),
        ];
        assert_eq!(script.handlers().len(), 2);
        assert_eq!(
            script.handler(&ScriptHandlerKind::Init, "loc_000").unwrap(),
            &init,
        );
        assert_eq!(
            script
                .handler(&ScriptHandlerKind::Activate, "obj_01")
                .unwrap(),
            &[copy(6, 2)],
        );

        // Audit records both emitted opcodes, skipped unsupported copy ops, and suppressed slot-1 ops.
        assert_eq!(extracted.tile_copy_audit.emitted_sync_0xe4, 1);
        assert_eq!(extracted.tile_copy_audit.emitted_vram_0xe5, 1);
        assert_eq!(extracted.tile_copy_audit.skipped_split_bank, 1);
        assert_eq!(extracted.tile_copy_audit.skipped_inverted_rect, 1);
        assert_eq!(
            extracted.tile_copy_audit.obj00_slot1_skipped_ops.get(&0xAD),
            Some(&1)
        );
        assert_eq!(
            extracted.tile_copy_audit.obj00_slot1_skipped_ops.get(&0xF1),
            Some(&1)
        );
        assert_eq!(
            extracted.tile_copy_audit.obj00_slot1_skipped_ops.get(&0xEA),
            Some(&1)
        );
        assert_eq!(
            extracted.tile_copy_audit.obj00_slot1_skipped_ops.get(&0x65),
            Some(&1)
        );
        assert_eq!(extracted.tile_copy_reqs["loc_000"].source_rects.len(), 2);
    }

    #[test]
    fn slot1_copy_tiles_runs_synchronously_before_yielding_pre_lines_and_survives_restore() {
        use pendulum_core::{GameDatabase, HotReloadTileEditPolicy, WorldSim};
        use pendulum_schema::{TileCell, TileCopyConfig};

        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[4, 4, 11, 11]);

        let mut ev = vec![0u8; 1 + OBJ_SLOT_TABLE_BYTES];
        ev[0] = 1;
        let o0_init = ev.len();
        // obj_00 slot 0 pre_lines yields with fade_screen(0, 15) before returning.
        ev.extend_from_slice(&[0xF1, 0x00, 0x00]);
        let o0_slot1 = ev.len();
        // obj_00 slot 1 ($C0:595C): copy walkable off-crop (2,2) -> solid visible (6,6).
        ev.extend_from_slice(&[0xE4, 2, 2, 2, 2, 6, 6, 0x2B, 0x00]);
        let o0_idle = ev.len();
        ev.push(0x00);

        let set_slot = |buf: &mut [u8], slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + slot * 2;
            buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };
        set_slot(&mut ev, 0, o0_init);
        set_slot(&mut ev, 1, o0_slot1);
        for slot in 2..16 {
            set_slot(&mut ev, slot, o0_idle);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut map = make_empty_map("loc_000", 16, 16);
        map.layers[0].tiles = vec![TileCell::default(); 256];
        map.collision[4 * 16 + 4] = true; // metatile (6, 6) -> local tile (4, 4)
        map.tile_copy = Some(TileCopyConfig {
            cell_tiles: 2,
            canvas_width: 64,
            canvas_height: 64,
            crop_origin_x: 4,
            crop_origin_y: 4,
            patches: Vec::new(),
        });
        let mut maps = vec![map];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");
        let program = ScriptProgram::parse(&extracted.scripts[0].source).expect("parse script");

        let db = GameDatabase {
            pack_ids: vec!["test".to_string()],
            entry_map: "loc_000".to_string(),
            entry_spawn: Some("default".to_string()),
            characters: BTreeMap::new(),
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps: BTreeMap::from([("loc_000".to_string(), maps.remove(0))]),
            scripts: BTreeMap::from([("loc_000".to_string(), program)]),
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot sim");
        assert!(
            !sim.current_map().collision[4 * 16 + 4],
            "$C0:595C slot-1 copy_tiles must run synchronously at map load before yielding pre_lines"
        );
        assert_eq!(
            sim.hot_reload_snapshot().tile_edits,
            HotReloadTileEditPolicy::ReevaluateInit
        );
        let mut legacy = sim.to_save_data();
        legacy.map_tile_copies.clear();
        sim.restore_save(&legacy).expect("restore legacy save");
        assert!(
            !sim.current_map().collision[4 * 16 + 4],
            "restore_save must not drop slot-1 copy_tiles behind yielding pre_lines"
        );
    }

    #[test]
    fn slot1_copy_tiles_preserves_preconditions_behind_actor_move_and_wait_and_skips_suppressed_flags()
     {
        use pendulum_core::{
            Direction, GameDatabase, HotReloadTileEditPolicy, InputFrame, WorldSim,
        };
        use pendulum_schema::{TileCell, TileCopyConfig};

        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[4, 4, 11, 11]);

        let n_objs = 3u8;
        let mut ev = vec![0u8; 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES];
        ev[0] = n_objs;

        let set_slot = |buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        // obj_00 slot 0 pre_lines: music + flag + conditional local var + wait(6) + sfx + independent local var.
        let o0_init = ev.len();
        ev.extend_from_slice(&[
            0xEA, 0x1E, // play_music("track_1e")
            0x65, 0x01, 0x20, // set_flag("rom_7f0020_b1", true)
            0x16, 0x20, 0x02, 0x06, 0x04, // if flag("rom_7f0020_b1")
            0x4F, 0x01, 0x04, //   set_var("rom_7f02_04", 1)
            0xAD, 0x06, // wait(6) (yielding)
            0xE8, 0x05, // play_sfx("sfx_05") (stays after wait)
            0x4F, 0x02, 0x05, // set_var("rom_7f02_05", 2) (independent precondition)
            0x00,
        ]);
        // obj_00 slot 1 ($C0:595C): depends on both local preconditions; also has suppressed-only flag branch.
        let o0_slot1 = ev.len();
        ev.extend_from_slice(&[
            0x12, 0x04, 0x01, 0x00, 0x0E, // if var("rom_7f02_04", "==", 1)
            0x12, 0x05, 0x02, 0x00, 0x09, //   if var("rom_7f02_05", "==", 2)
            0xE4, 2, 2, 2, 2, 6, 6, 0x2B, //     copy_tiles(2, 2, 1, 1, 6, 6, 11)
            0x16, 0x30, 0x04, 0x06, 0x03, // if flag("rom_7f0030_b2") (suppressed-only!)
            0xEA, 0x09, //   play_music -> suppressed in slot 1
            0x00,
        ]);
        let o0_idle = ev.len();
        ev.push(0x00);

        // obj_01: NPC 3 at (5, 5) -> tile (2, 2); conditional move_actor + face left, else hide.
        let o1_init = ev.len();
        ev.extend_from_slice(&[
            0x82, 0x03, 0x8B, 5, 5, // initial spawn at tile (2, 2)
            0x18, 0x0A, 0x07, // if var("rom_7f0000", "<", 10)
            0x8B, 7, 5,    //   move_actor("obj_01", 6, 2, 256) (yielding!)
            0x1B, //   face_actor("obj_01", "left") (must stay after move_actor)
            0x10, 0x02, // else
            0x91, //   set_actor_visible("obj_01", false)
            0x00,
        ]);

        // obj_02: NPC 4 at (8, 5) -> tile (8, 2); synchronous face up.
        let o2_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x04, 0x8B, 8, 5, 0x0F, 0x00]);

        set_slot(&mut ev, 0, 0, o0_init);
        set_slot(&mut ev, 0, 1, o0_slot1);
        for slot in 2..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        for slot in 0..16 {
            set_slot(&mut ev, 1, slot, o1_init);
            set_slot(&mut ev, 2, slot, o2_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut map = make_empty_map("loc_000", 16, 16);
        map.layers[0].tiles = vec![TileCell::default(); 256];
        map.collision[4 * 16 + 4] = true;
        map.tile_copy = Some(TileCopyConfig {
            cell_tiles: 2,
            canvas_width: 64,
            canvas_height: 64,
            crop_origin_x: 4,
            crop_origin_y: 4,
            patches: Vec::new(),
        });
        let mut maps = vec![map];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");

        // Suppressed-only slot-1 branch must not leak its flag into referenced_flags.
        assert!(extracted.referenced_flags.contains("rom_7f0020_b1"));
        assert!(!extracted.referenced_flags.contains("rom_7f0030_b2"));

        let src = &extracted.scripts[0].source;
        let program = ScriptProgram::parse(src).expect("parse script");

        let db = GameDatabase {
            pack_ids: vec!["test".to_string()],
            entry_map: "loc_000".to_string(),
            entry_spawn: Some("default".to_string()),
            characters: BTreeMap::new(),
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps: BTreeMap::from([("loc_000".to_string(), maps.remove(0))]),
            scripts: BTreeMap::from([("loc_000".to_string(), program)]),
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot sim");
        // Tick 0: all non-yield setup + slot-1 copy_tiles already ran synchronously.
        assert!(!sim.current_map().collision[4 * 16 + 4], "{src}");
        assert_eq!(sim.active_music(), Some("track_1e"));
        assert!(sim.flag("rom_7f0020_b1"));
        assert_eq!(sim.var("rom_7f02_04"), 1);
        assert_eq!(sim.var("rom_7f02_05"), 2);
        assert_eq!(
            sim.actors()
                .iter()
                .find(|a| a.id == "obj_02")
                .expect("obj_02")
                .facing,
            Direction::Up
        );
        assert_eq!(
            sim.hot_reload_snapshot().tile_edits,
            HotReloadTileEditPolicy::ReevaluateInit
        );

        // Restore legacy save with empty map_tile_copies: slot-1 copy_tiles must survive!
        let mut legacy = sim.to_save_data();
        legacy.map_tile_copies.clear();
        let mut restored = sim.clone();
        restored.restore_save(&legacy).expect("restore legacy save");
        assert!(!restored.current_map().collision[4 * 16 + 4], "{src}");

        // Ticking forward finishes deferred actor move (keeping final facing left) and wait + sfx.
        for _ in 0..20 {
            sim.tick(InputFrame::default());
        }
        let obj01 = sim
            .actors()
            .iter()
            .find(|a| a.id == "obj_01")
            .expect("obj_01");
        assert_eq!(obj01.facing, Direction::Left);
        assert!(obj01.x_subpx > 2 * 8 * 16);
        assert!(sim.take_queued_sfx().iter().any(|s| s == "sfx_05"));
    }

    #[test]
    fn slot1_copy_tiles_handles_nested_conditional_yields_and_self_mutating_branch() {
        use pendulum_core::{GameDatabase, HotReloadTileEditPolicy, InputFrame, WorldSim};
        use pendulum_schema::{TileCell, TileCopyConfig};

        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[4, 4, 11, 11]);

        let mut ev = vec![0u8; 1 + OBJ_SLOT_TABLE_BYTES];
        ev[0] = 1;
        let o0_init = ev.len();
        ev.extend_from_slice(&[
            // Outer conditional -> sync flag -> inner conditional -> sync local + nested wait + sfx.
            0x18, 0x0A, 0x10, // if var("rom_7f0000", "<", 10) (15B body -> rel=16)
            0x65, 0x00, 0x21, //   set_flag("rom_7f0021_b0", true)
            0x16, 0x21, 0x01, 0x06, 0x08, //   if flag("rom_7f0021_b0") (7B body -> rel=8)
            0x4F, 0x03, 0x06, //     set_var("rom_7f02_06", 3)
            0xAD, 0x04, //     wait(4) (nested conditional yield!)
            0xE8, 0x09, //     play_sfx("sfx_09")
            // Self-mutating one-shot branch (unread by slot 1): must stay intact in deferred.
            0x16, 0x22, 0x00, 0x00, 0x06, // if var("rom_7f0022", "==", 0) (5B body -> rel=6)
            0x65, 0x00, 0x22, //   set_flag("rom_7f0022_b0", true)
            0xF1, 0x00, //   fade_screen(0, 15)
            0x00,
        ]);
        let o0_slot1 = ev.len();
        ev.extend_from_slice(&[
            0x12, 0x06, 0x03, 0x00, 0x09, // if var("rom_7f02_06", "==", 3)
            0xE4, 2, 2, 2, 2, 6, 6, 0x2B, //   copy_tiles(2, 2, 1, 1, 6, 6, 11)
            0x00,
        ]);
        let o0_idle = ev.len();
        ev.push(0x00);

        let set_slot = |buf: &mut [u8], slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + slot * 2;
            buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };
        set_slot(&mut ev, 0, o0_init);
        set_slot(&mut ev, 1, o0_slot1);
        for slot in 2..16 {
            set_slot(&mut ev, slot, o0_idle);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut map = make_empty_map("loc_000", 16, 16);
        map.layers[0].tiles = vec![TileCell::default(); 256];
        map.collision[4 * 16 + 4] = true;
        map.tile_copy = Some(TileCopyConfig {
            cell_tiles: 2,
            canvas_width: 64,
            canvas_height: 64,
            crop_origin_x: 4,
            crop_origin_y: 4,
            patches: Vec::new(),
        });
        let mut maps = vec![map];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");
        let src = &extracted.scripts[0].source;
        let program = ScriptProgram::parse(src).expect("parse script");

        let db = GameDatabase {
            pack_ids: vec!["test".to_string()],
            entry_map: "loc_000".to_string(),
            entry_spawn: Some("default".to_string()),
            characters: BTreeMap::new(),
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps: BTreeMap::from([("loc_000".to_string(), maps.remove(0))]),
            scripts: BTreeMap::from([("loc_000".to_string(), program)]),
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot sim");
        assert!(!sim.current_map().collision[4 * 16 + 4], "{src}");
        assert!(sim.flag("rom_7f0021_b0"));
        assert_eq!(sim.var("rom_7f02_06"), 3);
        assert!(
            !sim.flag("rom_7f0022_b0"),
            "self-mutating deferred branch should wait behind earlier nested wait(4)"
        );
        assert_eq!(
            sim.hot_reload_snapshot().tile_edits,
            HotReloadTileEditPolicy::ReevaluateInit
        );

        let mut legacy = sim.to_save_data();
        legacy.map_tile_copies.clear();
        let mut restored = sim.clone();
        restored.restore_save(&legacy).expect("restore legacy save");
        assert!(!restored.current_map().collision[4 * 16 + 4], "{src}");

        // After 4 ticks, wait(4) ends, sfx_09 fires, and the self-mutating branch flips its flag and starts fade_screen(0, 15).
        for _ in 0..4 {
            sim.tick(InputFrame::default());
        }
        assert!(sim.take_queued_sfx().iter().any(|s| s == "sfx_09"));
        assert!(sim.flag("rom_7f0022_b0"));
        assert!(
            sim.is_script_busy(),
            "self-mutating branch's fade_screen(0, 15) must still run"
        );
    }

    #[test]
    fn init_phase_preserves_actor_facing_and_self_mutating_branch_end_to_end() {
        use pendulum_core::{Direction, GameDatabase, InputFrame, WorldSim};
        use pendulum_schema::{TileCell, TileCopyConfig};

        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[4, 4, 11, 11]);

        let n_objs = 2u8;
        let mut ev = vec![0u8; 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES];
        ev[0] = n_objs;
        let set_slot = |buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        // obj_00 slot 0: set flag b0, call obj_01 slot 1 (face up), then self-mutating branch with wait + sfx.
        let o0_init = ev.len();
        ev.extend_from_slice(&[
            0x65, 0x00, 0x20, // set_flag("rom_7f0020_b0", true)
            0x02, 0x02, 0x01, // call obj_01 slot 1 -> face_actor("obj_01", "up")
            0x16, 0x20, 0x01, 0x06, 0x08, // if flag("rom_7f0020_b0") (7B body)
            0x66, 0x00, 0x20, //   set_flag("rom_7f0020_b0", false)
            0xAD, 0x04, //   wait(4)
            0xE8, 0x07, //   play_sfx("sfx_07")
            0x00,
        ]);
        // obj_00 slot 1 ($C0:595C): reads flag b0 so needed_by_slot1 is true for obj_00's branch.
        let o0_slot1 = ev.len();
        ev.extend_from_slice(&[
            0x16, 0x20, 0x01, 0x06, 0x09, // if flag("rom_7f0020_b0") (8B body)
            0xE4, 2, 2, 2, 2, 6, 6, 0x2B, //   copy_tiles(2, 2, 1, 1, 6, 6, 11)
            0x00,
        ]);
        let o0_idle = ev.len();
        ev.push(0x00);

        // obj_01 slot 0: spawn at (5,5) -> tile (2,2), then conditionally move right to (7,5) -> tile (6,2).
        let o1_init = ev.len();
        ev.extend_from_slice(&[
            0x82, 0x03, 0x8B, 5, 5, // spawn NPC 3 at (2, 2)
            0x18, 0x0A, 0x04, // if var("rom_7f0000", "<", 10)
            0x8B, 7, 5, //   move_actor("obj_01", 6, 2, 256)
            0x00,
        ]);
        // obj_01 slot 1: face up (called by obj_00 slot 0 after actor init).
        let o1_face_up = ev.len();
        ev.extend_from_slice(&[0x0F, 0x00]);

        set_slot(&mut ev, 0, 0, o0_init);
        set_slot(&mut ev, 0, 1, o0_slot1);
        for slot in 2..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_face_up);
        for slot in 2..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut map = make_empty_map("loc_000", 16, 16);
        map.layers[0].tiles = vec![TileCell::default(); 256];
        map.tile_copy = Some(TileCopyConfig {
            cell_tiles: 2,
            canvas_width: 64,
            canvas_height: 64,
            crop_origin_x: 4,
            crop_origin_y: 4,
            patches: Vec::new(),
        });
        let mut maps = vec![map];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");
        let src = &extracted.scripts[0].source;
        let program = ScriptProgram::parse(src).expect("parse script");

        let db = GameDatabase {
            pack_ids: vec!["test".to_string()],
            entry_map: "loc_000".to_string(),
            entry_spawn: Some("default".to_string()),
            characters: BTreeMap::new(),
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps: BTreeMap::from([("loc_000".to_string(), maps.remove(0))]),
            scripts: BTreeMap::from([("loc_000".to_string(), program)]),
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot sim");
        let mut seen_sfx = sim.take_queued_sfx();
        for _ in 0..20 {
            sim.tick(InputFrame::default());
            seen_sfx.extend(sim.take_queued_sfx());
        }
        let obj01 = sim
            .actors()
            .iter()
            .find(|a| a.id == "obj_01")
            .expect("obj_01");
        assert_eq!(
            obj01.facing,
            Direction::Up,
            "obj_00 face_actor must not be overwritten by earlier actor_init move_actor:\n{src}"
        );
        assert!(
            seen_sfx.iter().any(|s| s == "sfx_07"),
            "self-mutating branch deferred sfx must not be dropped:\n{src}"
        );
    }

    #[test]
    fn decompiles_retail_op_1a_two_option_one_sided_and_multi_option_choices() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let n_objs = 3u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;

        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0x00]);
        let o0_idle = ev.len();
        ev.push(0x00);

        // obj_01: 1-sided Inn pattern (0xC0 0x00 0x06 -> lines 1..2; 0x1A 0x01 +5 -> take_gold(10) + heal_party)
        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 2, 1, 0x00]);
        let o1_act = ev.len();
        ev.extend_from_slice(&[
            0xC0, 0x00, 0x06, // lines 1..=2
            0x1A, 0x01, 0x05, // if choice == 1 (skip 4B body -> rel = 1 + 4 = 5)
            0xCE, 0x0A, 0x00, // take_gold(10)
            0xF8, // heal_party()
            0x00,
        ]);

        // obj_02: 3-option chained 0x1A pattern (0xC3 0x01 0x02 -> lines 0..=2)
        let o2_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x04, 0x8B, 4, 1, 0x00]);
        let o2_act = ev.len();
        ev.extend_from_slice(&[
            0xC3, 0x01, 0x02, // lines 0..=2
            0x1A, 0x00, 0x04, // if choice == 0 -> give_gold(10)
            0xCD, 0x0A, 0x00, //
            0x1A, 0x01, 0x04, // if choice == 1 -> give_gold(20)
            0xCD, 0x14, 0x00, //
            0x1A, 0x02, 0x02, // if choice == 2 -> heal_party()
            0xF8, //
            0x00,
        ]);

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_act);
        for slot in 2..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }
        set_slot(&mut ev, 2, 0, o2_init);
        set_slot(&mut ev, 2, 1, o2_act);
        for slot in 2..16 {
            set_slot(&mut ev, 2, slot, o2_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut dialogue_entries = BTreeMap::new();
        dialogue_entries.insert(
            "dlg.f80000.000".to_string(),
            DialogueEntry {
                speaker: None,
                portrait: None,
                lines: vec![
                    "Rest for 10 GP?".to_string(),
                    "Stay".to_string(),
                    "Leave".to_string(),
                ],
            },
        );
        dialogue_entries.insert(
            "dlg.f80000.001".to_string(),
            DialogueEntry {
                speaker: None,
                portrait: None,
                lines: vec![
                    "Option Alpha".to_string(),
                    "Option Beta".to_string(),
                    "Option Gamma".to_string(),
                ],
            },
        );
        let dialogue_tables = BTreeMap::from([("bank_f80000".to_string(), dialogue_entries)]);
        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted = extract_location_events(&rom, &mut maps, &dialogue_tables)
            .expect("extract retail 0x1A choices");
        let src = &extracted.scripts[0].source;
        ScriptProgram::parse(src).expect("generated retail choice script must parse cleanly");

        assert!(src.contains("choice(\"dlg.f80000.000\")"), "{src}");
        assert!(src.contains("option(\"Stay\")"), "{src}");
        assert!(src.contains("option(\"Leave\")"), "{src}");
        assert!(src.contains("take_gold(10)"), "{src}");
        assert!(src.contains("heal_party()"), "{src}");

        assert!(src.contains("choice(\"dlg.f80000.001\")"), "{src}");
        assert!(src.contains("option(\"Option Alpha\")"), "{src}");
        assert!(src.contains("option(\"Option Beta\")"), "{src}");
        assert!(src.contains("option(\"Option Gamma\")"), "{src}");
        assert!(src.contains("give_gold(10)"), "{src}");
        assert!(src.contains("give_gold(20)"), "{src}");
    }

    #[test]
    fn decompiles_retail_gold_branch_item_count_special_screens_speed_and_regroup() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let code_base = 1 + 2 * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = 2;
        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0x00]);
        let o0_idle = ev.len();
        ev.push(0x00);

        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 2, 1, 0x00]);
        let o1_act = ev.len();
        ev.extend_from_slice(&[
            0xC9, 0x02, 0x13, // count_item("item_002", "rom_7f02_13")
            0xCB, 0x02, // take_item("item_002", 1)
            0xCC, 0x64, 0x00,
            0x06, // if has_gold(100) { take_gold(100); else ... } -> skip 3+2=5 -> rel=6
            0xCE, 0x64, 0x00, // take_gold(100)
            0x10, 0x04, // else skip 3B give_gold -> rel=1+3=4
            0xCD, 0x0A, 0x00, // give_gold(10)
            0xC8, 0x00, // open_party_switch()
            0xC8, 0x40, // open_save_menu()
            0xC8, 0xC2, // rename_character("pc_2")
            0xC8, 0xC7, // rename_vehicle()
            0x84, 0x00, // set_actor_solid("obj_01", false)
            0x89, 0x04, // move speed 4 -> 48 subpx
            0x96, 3, 2, // move_actor("obj_01", 6, 4, 48)
            0x92, 0, 16,   // move_actor_vector("obj_01", 0, 16, 48)
            0xDA, // regroup_party()
            0x00,
        ]);

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_act);
        for slot in 2..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let dialogue_tables = BTreeMap::new();
        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted = extract_location_events(&rom, &mut maps, &dialogue_tables)
            .expect("extract retail gold/item/special ops");
        let src = &extracted.scripts[0].source;
        ScriptProgram::parse(src).expect("generated script must parse cleanly");

        assert!(
            src.contains("count_item(\"item_002\", \"rom_7f02_13\")"),
            "{src}"
        );
        assert!(src.contains("take_item(\"item_002\", 1)"), "{src}");
        assert!(src.contains("if has_gold(100) {"), "{src}");
        assert!(src.contains("take_gold(100)"), "{src}");
        assert!(src.contains("give_gold(10)"), "{src}");
        assert!(src.contains("open_party_switch()"), "{src}");
        assert!(src.contains("open_save_menu()"), "{src}");
        assert!(src.contains("rename_character(\"pc_2\")"), "{src}");
        assert!(src.contains("rename_vehicle()"), "{src}");
        assert!(src.contains("set_actor_solid(\"obj_01\", false)"), "{src}");
        assert!(src.contains("move_actor(\"obj_01\", 6, 4, 48)"), "{src}");
        assert!(
            src.contains("move_actor_vector(\"obj_01\", 0, 16, 48)"),
            "{src}"
        );
        assert!(src.contains("regroup_party()"), "{src}");
    }

    #[test]
    fn spawns_hybrid_pc_npc_objects_with_post_init_reveal_and_obj00_b8_startup() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let n_objs = 2u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;
        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        // obj_00: empty pre-init, then 0xB8 string table + 0x12 local var guard setting var=1.
        let o0_init = ev.len();
        ev.extend_from_slice(&[
            0x00, 0xB8, 0x00, 0xBA, 0xFC, 0x12, 0x08, 0x00, 0x00, 0x03, 0x75, 0x08, 0x00,
        ]);
        let o0_idle = ev.len();
        ev.push(0x00);

        // obj_01: hybrid PC-1 object (if in_party(1) { 0x5C } else { 0x81 01; 0x8B 3 4; 0x91 })
        // followed post-0x00 by conditional reveal (if flag 7f0054_b7 { 0x90; 0x96 2 3; 0x0F }).
        let o1_init = ev.len();
        ev.extend_from_slice(&[
            0xD2, 0x01, 0x04, // if in_party("pc_1")
            0x5C, // LoadPC 1 -> hides NPC actor
            0x10, 0x07, // else skip 6B (1+6=7)
            0x81, 0x01, // LoadPC_NPC 1
            0x8B, 3, 4,    // tile (6, 8)
            0x91, // hide initially
            0x00, // post-init reveal block
            0x16, 0x54, 0x80, 0x06, 0x06, // if flag("rom_7f0054_b7") (1+5=6)
            0x90, // show
            0x96, 2, 3,    // snap to (4, 6)
            0x0F, // face up
            0x00,
        ]);
        let o1_act = ev.len();
        ev.extend_from_slice(&[0xD3, 0x01, 0x5C, 0x00]); // add_party("pc_1") + handoff hide

        set_slot(&mut ev, 0, 0, o0_init);
        for slot in 1..16 {
            set_slot(&mut ev, 0, slot, o0_idle);
        }
        set_slot(&mut ev, 1, 0, o1_init);
        set_slot(&mut ev, 1, 1, o1_act);
        for slot in 2..16 {
            set_slot(&mut ev, 1, slot, o1_init);
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted = extract_location_events(&rom, &mut maps, &BTreeMap::new())
            .expect("extract hybrid pc npc");
        assert_eq!(maps[0].actors.len(), 1);
        assert_eq!(maps[0].actors[0].sprite, "pc_1");
        let src = &extracted.scripts[0].source;
        ScriptProgram::parse(src).expect("generated hybrid script parses");
        assert!(src.contains("add_party(\"pc_1\")"), "{src}");
        assert!(
            src.contains("set_actor_visible(\"obj_01\", false)"),
            "{src}"
        );
        assert!(src.contains("set_actor_visible(\"obj_01\", true)"), "{src}");
        assert!(src.contains("move_actor(\"obj_01\", 4, 6, 256)"), "{src}");
        assert!(src.contains("set_var(\"rom_7f02_08\", 1)"), "{src}");
    }

    #[test]
    fn decompiles_switch_19_1a_shorthand_waits_anims_cross_facing_and_dynamic_moves() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let n_objs = 3u8;
        let code_base = 1 + usize::from(n_objs) * OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = n_objs;
        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0x00]);
        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x03, 0x8B, 2, 2, 0x00]);
        let o2_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x04, 0x8B, 4, 3, 0x00]);

        let o1_act = ev.len();
        ev.extend_from_slice(&[
            0x19, 0x04, // copy_var("rom_7f0a80", "rom_7f02_04")
            0x1A, 0x02, 0x02, // if var("rom_7f0a80", "==", 2) { 0xB3 } (rel=1+1=2)
            0xB3, // play_actor_anim("obj_01", 0, true)
            0xB4, // play_actor_anim("obj_01", 1, true)
            0xB7, 0x05, 0x02, // play_actor_anim("obj_01", 5, false)
            0xB9, 0xBA, 0xBC, 0xBD, // wait(4/8/16/32)
            0x1E, 0x04, // face_actor("obj_02", "up")
            0xA8, 0x04, // face_actor_actor("obj_01", "obj_02")
            0x7A, 3, 4, 2, // move_actor("obj_01", 6, 8, 128)
            0x8C, 0x06, 0x08, // move_actor_vars("obj_01", "rom_7f02_06", "rom_7f02_08", 256)
            0x94, 0x04, // move_actor_to_actor("obj_01", "obj_02")
            0x95, 0x00, // move_actor_to_player("obj_01")
            0x7F, 0x0A, // random_var("rom_7f02_0a")
            0x00,
        ]);

        for slot in 0..16 {
            set_slot(&mut ev, 0, slot, o0_init);
            set_slot(&mut ev, 1, slot, o1_init);
            set_slot(&mut ev, 2, slot, o2_init);
        }
        set_slot(&mut ev, 1, 1, o1_act);

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract ops");
        let src = &extracted.scripts[0].source;
        ScriptProgram::parse(src).expect("generated script parses");
        assert!(
            src.contains("copy_var(\"rom_7f0a80\", \"rom_7f02_04\")"),
            "{src}"
        );
        assert!(src.contains("if var(\"rom_7f0a80\", \"==\", 2) {"), "{src}");
        assert!(
            src.contains("play_actor_anim(\"obj_01\", 0, true)"),
            "{src}"
        );
        assert!(
            src.contains("play_actor_anim(\"obj_01\", 1, true)"),
            "{src}"
        );
        assert!(
            src.contains("play_actor_anim(\"obj_01\", 5, false)"),
            "{src}"
        );
        assert!(src.contains("wait(4)"), "{src}");
        assert!(src.contains("wait(8)"), "{src}");
        assert!(src.contains("wait(16)"), "{src}");
        assert!(src.contains("wait(32)"), "{src}");
        assert!(src.contains("face_actor(\"obj_02\", \"up\")"), "{src}");
        assert!(
            src.contains("face_actor_actor(\"obj_01\", \"obj_02\")"),
            "{src}"
        );
        assert!(src.contains("move_actor(\"obj_01\", 6, 8, 128)"), "{src}");
        assert!(
            src.contains("move_actor_vars(\"obj_01\", \"rom_7f02_06\", \"rom_7f02_08\", 256)"),
            "{src}"
        );
        assert!(
            src.contains("move_actor_to_actor(\"obj_01\", \"obj_02\")"),
            "{src}"
        );
        assert!(src.contains("move_actor_to_player(\"obj_01\")"), "{src}");
        assert!(src.contains("random_var(\"rom_7f02_0a\")"), "{src}");
    }

    #[test]
    fn opcode_0c_wakes_post_init_battle_coroutine() {
        let mut rom_bytes = vec![0u8; crate::HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let n_objs = 3usize;
        let mut ev = vec![0u8; 1 + n_objs * OBJ_SLOT_TABLE_BYTES];
        ev[0] = n_objs as u8;
        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0x00]);

        // obj_01: trigger at (2, 2) whose touch wakes obj_02 via `0x0C 0x04` (obj_02 << 1).
        let o1_init = ev.len();
        ev.extend_from_slice(&[0x8B, 2, 2, 0x00]);
        let o1_touch = ev.len();
        ev.extend_from_slice(&[0x0C, 0x04, 0x00]);

        // obj_02: enemy_010 whose post-0x00 coroutine runs a 0xD8 boss battle and sets a flag.
        let o2_init = ev.len();
        ev.extend_from_slice(&[
            0x83, 10, 0x00, 0x8B, 4, 2, 0x00, // init + return
            0xD8, 0x93, 0xC0, // start_battle
            0x65, 0x05, 0xF3, // set_flag("rom_7f00f3_b5", true)
            0x00,
        ]);

        for slot in 0..16 {
            set_slot(&mut ev, 0, slot, o0_init);
            set_slot(&mut ev, 1, slot, o1_init);
            set_slot(&mut ev, 2, slot, o2_init);
        }
        set_slot(&mut ev, 1, 2, o1_touch);

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted =
            extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract 0x0C wake");
        let src = &extracted.scripts[0].source;
        ScriptProgram::parse(src).expect("generated script parses");
        assert!(src.contains("handler touch(\"obj_01\")"), "{src}");
        assert!(
            src.contains("start_battle(\"enc_loc_000_93_c0\", \"enemy_010\")"),
            "{src}"
        );
        assert!(src.contains("set_flag(\"rom_7f00f3_b5\", true)"), "{src}");
    }

    #[test]
    fn local_var_spin_wait_does_not_swallow_post_wait_battle() {
        let mut rom_bytes = vec![0u8; crate::HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let n_objs = 3usize;
        let mut ev = vec![0u8; 1 + n_objs * OBJ_SLOT_TABLE_BYTES];
        ev[0] = n_objs as u8;
        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        // obj_00: map init calls obj_01 slot 2 (Black Omen Queen Zeal `loc_107` pattern)
        // and obj_01 slot 3 (an unwritten local-var gate that must stay guarded).
        let o0_init = ev.len();
        ev.extend_from_slice(&[0x02, 0x02, 0x02, 0x00]); // call obj_01 slot 2

        let o1_init = ev.len();
        ev.extend_from_slice(&[0x8B, 2, 2, 0x00]);

        // obj_01 slot 1 (activate): unwritten local-var spin-wait on `rom_7f02_05 == 0`
        // must remain gated so `set_flag("rom_7f01f6_b4", true)` cannot run unconditionally.
        let o1_act = ev.len();
        ev.extend_from_slice(&[
            0x12, 0x05, 0x00, 0x00,
            0x03, // if rom_7f02_05 == 0 -> target = pos+4+3 skips `11 06`
            0x11, 0x06, // backward jump
            0x65, 0x84, 0xF6, // set_flag("rom_7f01f6_b4", true)
            0x00,
        ]);

        // obj_01 slot 2: writes `rom_7f02_0b` before spin-waiting on `rom_7f02_0b == 1`
        // (same-handler coordination pattern from `loc_107`), then starts boss battle.
        let o1_slot2 = ev.len();
        ev.extend_from_slice(&[
            0x5B, 0x01, 0x0B, // add_var("rom_7f02_0b", 1)
            0x12, 0x0B, 0x01, 0x00, 0x04, // if rom_7f02_0b == 1
            0xAD, 0x04, // wait(4)
            0x11, 0x08, // spin-wait backward jump
            0xD8, 0x93, 0xC0, // start_battle
            0x65, 0x83, 0xF6, // set_flag("rom_7f01f6_b3", true)
            0x00,
        ]);

        // obj_02: boss enemy_176 present on map.
        let o2_init = ev.len();
        ev.extend_from_slice(&[0x83, 176, 0x00, 0x8B, 4, 2, 0x00]);

        for slot in 0..16 {
            set_slot(&mut ev, 0, slot, o0_init);
            set_slot(&mut ev, 1, slot, o1_init);
            set_slot(&mut ev, 2, slot, o2_init);
        }
        set_slot(&mut ev, 1, 1, o1_act);
        set_slot(&mut ev, 1, 2, o1_slot2);

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted = extract_location_events(&rom, &mut maps, &BTreeMap::new())
            .expect("extract local spin-wait");
        let src = &extracted.scripts[0].source;
        ScriptProgram::parse(src).expect("generated script parses");
        assert!(
            src.contains("start_battle(\"enc_loc_000_93_c0\", \"enemy_176\")"),
            "{src}"
        );
        assert!(src.contains("set_flag(\"rom_7f01f6_b3\", true)"), "{src}");
        assert!(
            !src.contains("} else {\n        start_battle"),
            "same-handler coordination spin-wait must not trap battle in unreachable else:\n{src}"
        );
        // Unwritten local-var gate must stay guarded by `not var("rom_7f02_05", "==", 0)`.
        assert!(
            src.contains(
                "if not var(\"rom_7f02_05\", \"==\", 0) {\n    set_flag(\"rom_7f01f6_b4\", true)"
            ),
            "unwritten local-var gate must stay blocked when gate var is 0:\n{src}"
        );
    }

    #[test]
    fn choice_1a_three_options_propagates_shared_else_to_all_remaining_slots() {
        let mut rom_bytes = vec![0u8; crate::HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let n_objs = 2usize;
        let mut ev = vec![0u8; 1 + n_objs * OBJ_SLOT_TABLE_BYTES];
        ev[0] = n_objs as u8;
        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x10, 0xC1, 0x00]); // string table 0xC11000
        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x01, 0x8B, 2, 2, 0x00]);
        // 3-option decision box (lines 0..=2 => line_spec = (0<<2)|2 = 0x02):
        // 0x1A 0x00 <skip>: option 0 sets flag b0, else (options 1 AND 2) sets flag b1.
        let o1_act = ev.len();
        ev.extend_from_slice(&[
            0xC0, 0x00, 0x02, // choice dlg.c11000.000, lines 0..=2
            0x1A, 0x00, 0x06, // if choice == 0 else target = +6 (skips 65 80 F6 10 04)
            0x65, 0x80, 0xF6, // then (option 0): set_flag("rom_7f01f6_b0", true)
            0x10, 0x04, // jump over else (`65 81 F6`)
            0x65, 0x81, 0xF6, // else (options 1 & 2): set_flag("rom_7f01f6_b1", true)
            0x00,
        ]);

        for slot in 0..16 {
            set_slot(&mut ev, 0, slot, o0_init);
            set_slot(&mut ev, 1, slot, o1_init);
        }
        set_slot(&mut ev, 1, 1, o1_act);

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let mut dlg_table = BTreeMap::new();
        dlg_table.insert(
            "dlg.c11000.000".to_string(),
            DialogueEntry {
                speaker: None,
                portrait: None,
                lines: vec![
                    "First".to_string(),
                    "Second".to_string(),
                    "Third".to_string(),
                ],
            },
        );
        let mut dlg_tables = BTreeMap::new();
        dlg_tables.insert("c11000".to_string(), dlg_table);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted = extract_location_events(&rom, &mut maps, &dlg_tables)
            .expect("extract 3-option 0x1A choice");
        let src = &extracted.scripts[0].source;
        ScriptProgram::parse(src).expect("generated 3-option choice script parses");
        assert!(src.contains("option(\"First\") {"), "{src}");
        assert!(src.contains("option(\"Second\") {"), "{src}");
        assert!(src.contains("option(\"Third\") {"), "{src}");
        let shared_else_hits = src.matches("set_flag(\"rom_7f01f6_b1\", true)").count();
        assert_eq!(
            shared_else_hits, 2,
            "shared else branch must populate both remaining choice options (Second & Third):\n{src}"
        );
    }

    #[test]
    fn conditional_npc_sprite_load_spawns_invisible_trigger_and_emits_set_actor_sprite() {
        let mut rom_bytes = vec![0u8; crate::HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 7, 7]);

        let n_objs = 3usize;
        let mut ev = vec![0u8; 1 + n_objs * OBJ_SLOT_TABLE_BYTES];
        ev[0] = n_objs as u8;
        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        let o0_init = ev.len();
        ev.push(0x00);

        // obj_01: conditional NPC sprite load (`loc_002` `obj_11` bed pattern):
        // if rom_7f02_0d == 1 { pos(2, 2); load_npc(150); } else { pos_fixed8(2, 3); }
        let o1_init = ev.len();
        ev.extend_from_slice(&[
            0x12, 0x0D, 0x01, 0x00,
            0x08, // if local[0x0d] == 1 else skip 7B (`8b 02 02 82 96 10 06`)
            0x8B, 0x02, 0x02, // metatile (2, 2)
            0x82, 0x96, // load npc_150
            0x10, 0x06, // skip `8d 00 02 80 02` (5B + 1B operand)
            0x8D, 0x00, 0x02, 0x80, 0x02, // fixed8 (2, 2.5) without sprite
            0x00,
        ]);
        let o1_act = ev.len();
        ev.extend_from_slice(&[0xE8, 0x01, 0x00]);

        // obj_02: plain invisible trigger.
        let o2_init = ev.len();
        ev.extend_from_slice(&[0x8B, 0x03, 0x03, 0x00]);
        let o2_act = ev.len();
        ev.extend_from_slice(&[0xE8, 0x02, 0x00]);

        for slot in 0..16 {
            set_slot(&mut ev, 0, slot, o0_init);
            set_slot(&mut ev, 1, slot, o1_init);
            set_slot(&mut ev, 2, slot, o2_init);
        }
        set_slot(&mut ev, 1, 1, o1_act);
        set_slot(&mut ev, 2, 1, o2_act);

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted = extract_location_events(&rom, &mut maps, &BTreeMap::new())
            .expect("extract conditional npc sprite");

        assert!(extracted.npc_indices.contains(&150));
        let obj1 = maps[0].actors.iter().find(|a| a.id == "obj_01").unwrap();
        assert_eq!(obj1.sprite, "trigger");
        assert_eq!(obj1.tint, [0, 0, 0, 0]);
        let obj2 = maps[0].actors.iter().find(|a| a.id == "obj_02").unwrap();
        assert_eq!(obj2.sprite, "trigger");
        assert_eq!(obj2.tint, [0, 0, 0, 0]);

        let src = &extracted.scripts[0].source;
        ScriptProgram::parse(src).expect("generated script parses");
        assert!(
            src.contains("set_actor_sprite(\"obj_01\", \"npc_150\")"),
            "{src}"
        );
    }

    #[test]
    fn obj00_polled_player_coords_refresh_handlers_with_crop_offset_and_actor_init_priority() {
        let mut rom_bytes = vec![0u8; crate::HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        // Nonzero crop origin (x0 = 5, y0 = 3) spanning 8x8 metatiles (16x16 tiles).
        rom_bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[5, 3, 12, 10]);

        let n_objs = 3usize;
        let mut ev = vec![0u8; 1 + n_objs * OBJ_SLOT_TABLE_BYTES];
        ev[0] = n_objs as u8;
        let set_slot = |ev_buf: &mut [u8], obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * OBJ_SLOT_TABLE_BYTES + slot * 2;
            ev_buf[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };

        // obj_00: init ends at 0x00, then continuously polls player coords into (0x06, 0x07).
        let o0_init = ev.len();
        ev.extend_from_slice(&[
            0x00, // end of init
            0x22, 0x00, 0x06, 0x07, // get_player_pos("rom_7f02_06", "rom_7f02_07")
            0x11, 0x05, // loop back 5 bytes to 0x22
        ]);

        // obj_01: sets initial 0x8E priority 0x33 (51) in slot-0 init; activate guards on
        // cartridge X == 7 (local metatile 2 + crop x0 = 5) without calling 0x22 itself.
        let o1_init = ev.len();
        ev.extend_from_slice(&[0x8B, 0x07, 0x05, 0x8E, 0x33, 0x00]);
        let o1_act = ev.len();
        ev.extend_from_slice(&[
            0x12, 0x06, 0x07, 0x00, 0x04, // if var("rom_7f02_06", "==", 7) else skip 3B
            0xE8, 0x01, // play_sfx("sfx_01")
            0x00,
        ]);

        // obj_02: activate already refreshes 0x06/0x07 before reading -> MUST NOT duplicate.
        let o2_init = ev.len();
        ev.extend_from_slice(&[0x8B, 0x08, 0x06, 0x00]);
        let o2_act = ev.len();
        ev.extend_from_slice(&[
            0x22, 0x00, 0x06, 0x07, // own get_player_pos (also gets crop offset!)
            0x12, 0x06, 0x07, 0x00, 0x04, // if var("rom_7f02_06", "==", 7)
            0xE8, 0x02, // play_sfx("sfx_02")
            0x00,
        ]);

        for slot in 0..16 {
            set_slot(&mut ev, 0, slot, o0_init);
            set_slot(&mut ev, 1, slot, o1_init);
            set_slot(&mut ev, 2, slot, o2_init);
        }
        set_slot(&mut ev, 1, 1, o1_act);
        set_slot(&mut ev, 2, 1, o2_act);

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut maps = vec![make_empty_map("loc_000", 16, 16)];
        let extracted = extract_location_events(&rom, &mut maps, &BTreeMap::new())
            .expect("extract polled player coords");
        let src = &extracted.scripts[0].source;
        let program = ScriptProgram::parse(src).expect("generated script parses");

        assert!(
            src.contains("set_actor_priority(\"obj_01\", 51)"),
            "actor slot-0 init 0x8E must emit set_actor_priority:\n{src}"
        );

        let obj1_block = src
            .split("handler activate(\"obj_01\") {")
            .nth(1)
            .and_then(|s| s.split("\n}\n").next())
            .expect("obj_01 activate handler");
        assert!(
            obj1_block
                .trim_start()
                .starts_with("get_player_pos(\"rom_7f02_06\", \"rom_7f02_07\")\n  add_var(\"rom_7f02_06\", 5)\n  add_var(\"rom_7f02_07\", 3)"),
            "obj_01 must refresh polled player coords with crop origin offset (5, 3):\n{obj1_block}"
        );
        let obj2_block = src
            .split("handler activate(\"obj_02\") {")
            .nth(1)
            .and_then(|s| s.split("\n}\n").next())
            .expect("obj_02 activate handler");
        assert_eq!(
            obj2_block
                .matches("get_player_pos(\"rom_7f02_06\", \"rom_7f02_07\")")
                .count(),
            1,
            "obj_02 must not duplicate its own get_player_pos:\n{obj2_block}"
        );
        assert!(
            obj2_block.contains("add_var(\"rom_7f02_06\", 5)")
                && obj2_block.contains("add_var(\"rom_7f02_07\", 3)"),
            "explicit 0x22 must also apply nonzero crop origin offset:\n{obj2_block}"
        );
        assert!(
            program
                .handler(&ScriptHandlerKind::Activate, "obj_01")
                .is_some()
        );
    }

    mod paired;
}
