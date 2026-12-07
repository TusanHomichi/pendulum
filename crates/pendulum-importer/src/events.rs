use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{ActorSpawn, DialogueEntry, MapDef, RecordEntry, RecordTable};

use crate::export::ImportError;
use crate::maps::{LOCATION_COUNT, LOCATION_TABLE_OFFSET};
use crate::rom::RomImage;
use crate::text::EVENT_PTR_TABLE_OFFSET;
use crate::tilesets::decompress_snes_ptr;

const LOCATION_STRIDE: usize = 14;
const OBJ_SLOT_TABLE_BYTES: usize = 32;
const MAX_BRANCH_DEPTH: usize = 8;

/// Base instruction lengths (`1..=18`) for all 256 SNES location-event opcodes.
#[rustfmt::skip]
const OPCODE_BASE_LENS: [u8; 256] = [
//   0  1  2  3  4  5  6  7  8  9  A  B  C  D  E  F
     1, 1, 3, 3, 3, 3, 3, 3, 1, 1, 2, 2, 2, 2, 2, 1, // 00..0F
     2, 2, 5, 5, 5, 5, 5, 1, 3, 2, 3, 1, 3, 1, 2, 2, // 10..1F
     2, 4, 4, 3, 3, 2, 2, 3, 3, 2, 1, 1, 3, 2, 2, 3, // 20..2F
     1, 2, 1, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, // 30..3F
     1, 1, 1, 1, 1, 1, 1, 1, 5, 5, 5, 6, 5, 5, 6, 3, // 40..4F
     4, 3, 3, 4, 4, 2, 4, 1, 4, 4, 2, 3, 1, 3, 3, 3, // 50..5F
     3, 3, 1, 3, 3, 3, 3, 3, 1, 3, 1, 3, 1, 1, 3, 3, // 60..6F
     1, 2, 2, 2, 1, 2, 2, 2, 1, 1, 4, 5, 2, 2, 1, 2, // 70..7F
     2, 2, 2, 3, 2, 1, 1, 2, 2, 2, 2, 3, 3, 5, 2, 2, // 80..8F
     1, 1, 3, 1, 2, 2, 3, 3, 3, 3, 3, 1, 3, 2, 2, 2, // 90..9F
     3, 3, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, // A0..AF
     1, 1, 1, 1, 1, 2, 2, 3, 4, 1, 1, 2, 1, 1, 1, 1, // B0..BF
     3, 2, 2, 3, 3, 1, 1, 2, 2, 2, 2, 1, 3, 3, 1, 3, // C0..CF
     2, 2, 3, 2, 2, 3, 2, 3, 3, 7, 1, 1, 5, 5, 5, 5, // D0..DF
     5, 5, 5, 2, 8, 8, 5, 3, 2, 1, 2, 3, 4, 1, 1, 1, // E0..EF
     2, 3, 1, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 18, 2, // F0..FF
];

/// One decompiled `.script` source file keyed by map ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedScript {
    pub id: String,
    pub source: String,
}

/// Output of location-event decompilation and actor extraction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractedEvents {
    pub scripts: Vec<ExtractedScript>,
    pub npc_indices: Vec<usize>,
    pub actor_spawns: usize,
}

#[derive(Debug, Clone, Copy)]
struct LocInfo {
    ev_id: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    width: usize,
    height: usize,
}

impl LocInfo {
    fn metatile_to_tile(&self, mx: u8, my: u8) -> Option<(u16, u16)> {
        let mx = usize::from(mx);
        let my = usize::from(my);
        if (self.x0..=self.x1).contains(&mx) && (self.y0..=self.y1).contains(&my) {
            Some((((mx - self.x0) * 2) as u16, ((my - self.y0) * 2) as u16))
        } else {
            None
        }
    }

    fn fixed8_to_tile(&self, x_lo: u8, x_hi: u8, y_lo: u8, y_hi: u8) -> Option<(u16, u16)> {
        let hx = usize::from(x_hi);
        let hy = usize::from(y_hi);
        if (self.x0..=self.x1).contains(&hx) && (self.y0..=self.y1).contains(&hy) {
            let tx =
                ((hx - self.x0) * 2 + usize::from(x_lo >= 0x80)).min(self.width.saturating_sub(1));
            let ty =
                ((hy - self.y0) * 2 + usize::from(y_lo >= 0x80)).min(self.height.saturating_sub(1));
            Some((tx as u16, ty as u16))
        } else {
            None
        }
    }
}

#[derive(Debug, Default)]
struct InitProbe {
    is_pc: bool,
    npc_id: Option<usize>,
    enemy_id: Option<usize>,
    pos: Option<(u16, u16)>,
    solid: Option<bool>,
}

/// Decompiles location event scripts from the ROM, populates [`MapDef::actors`] and
/// [`MapDef::script`], and returns readable `.script` files plus referenced NPC packet IDs.
pub fn extract_location_events(
    rom: &RomImage,
    maps: &mut [MapDef],
    dialogue_tables: &BTreeMap<String, RecordTable<DialogueEntry>>,
) -> Result<ExtractedEvents, ImportError> {
    let valid_dialogue: BTreeMap<&str, &DialogueEntry> = dialogue_tables
        .values()
        .flat_map(|tbl| {
            tbl.0.iter().filter_map(|(k, v)| match v {
                RecordEntry::Value(entry) => Some((k.as_str(), entry)),
                RecordEntry::Delete { .. } => None,
            })
        })
        .collect();
    let valid_maps: BTreeSet<String> = maps.iter().map(|m| m.id.clone()).collect();

    let mut loc_meta: BTreeMap<usize, LocInfo> = BTreeMap::new();
    for loc_id in 0..LOCATION_COUNT {
        let rec = rom.slice(
            LOCATION_TABLE_OFFSET + loc_id * LOCATION_STRIDE,
            LOCATION_STRIDE,
        )?;
        let ev_id = usize::from(u16::from_le_bytes([rec[8], rec[9]]));
        let x0 = usize::from(rec[10]);
        let y0 = usize::from(rec[11]);
        let x1 = usize::from(rec[12]);
        let y1 = usize::from(rec[13]);
        loc_meta.insert(
            loc_id,
            LocInfo {
                ev_id,
                x0,
                y0,
                x1,
                y1,
                width: (x1.saturating_sub(x0) + 1) * 2,
                height: (y1.saturating_sub(y0) + 1) * 2,
            },
        );
    }

    let mut ev_cache: BTreeMap<usize, Option<Vec<u8>>> = BTreeMap::new();
    let mut npc_indices = BTreeSet::new();
    let mut scripts = Vec::new();
    let mut actor_spawns = 0usize;

    for map in maps.iter_mut() {
        let Some(loc_id) = map
            .id
            .strip_prefix("loc_")
            .and_then(|s| s.parse::<usize>().ok())
        else {
            continue;
        };
        let Some(mut bounds) = loc_meta.get(&loc_id).copied() else {
            continue;
        };
        bounds.width = usize::from(map.width);
        bounds.height = usize::from(map.height);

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

        let ctx = DecompileCtx {
            ev,
            bounds,
            valid_dialogue: &valid_dialogue,
            valid_maps: &valid_maps,
        };

        let mut handler_blocks: BTreeMap<(&'static str, String), Vec<String>> = BTreeMap::new();

        // Map controller init handler (`obj_00`, slot `0`): safe music / string-table setup only.
        if let Some((start, end)) = fn_range(ev, &fn_starts, obj_slot(ev, 0, 0)) {
            let mut str_table = default_str_table;
            let body = decompile_slice(&ctx, start, end, "obj_00", &mut str_table, true, 0);
            if !body.is_empty() {
                handler_blocks.insert(("init", map.id.clone()), body);
            }
        }

        // Objects `0..n_objs`: NPCs, enemies, and interactive trigger zones.
        for obj_idx in 0..n_objs {
            let f_init = obj_slot(ev, obj_idx, 0);
            let f_act = obj_slot(ev, obj_idx, 1);
            let f_touch = obj_slot(ev, obj_idx, 2);

            let Some((i_start, i_end)) = fn_range(ev, &fn_starts, f_init) else {
                continue;
            };
            let probe = probe_object_init(ev, i_start, i_end, bounds);
            if probe.is_pc {
                continue;
            }
            let Some((tile_x, tile_y)) = probe.pos else {
                continue;
            };

            let actor_id = format!("obj_{obj_idx:02}");
            let mut act_body = Vec::new();
            if f_act != f_init
                && let Some((a_start, a_end)) = fn_range(ev, &fn_starts, f_act)
            {
                let mut st = default_str_table;
                act_body = decompile_slice(&ctx, a_start, a_end, &actor_id, &mut st, false, 0);
            }

            let mut touch_body = Vec::new();
            if f_touch != f_init
                && let Some((t_start, t_end)) = fn_range(ev, &fn_starts, f_touch)
            {
                let mut st = default_str_table;
                touch_body = decompile_slice(&ctx, t_start, t_end, &actor_id, &mut st, false, 0);
            }

            let spawn = if let Some(npc_id) = probe.npc_id {
                npc_indices.insert(npc_id);
                ActorSpawn {
                    id: actor_id.clone(),
                    name: format!("NPC {npc_id:03}"),
                    sprite: format!("npc_{npc_id:03}"),
                    tile_x,
                    tile_y,
                    solid: probe.solid.unwrap_or(true),
                    tint: [235, 195, 95, 255],
                }
            } else if let Some(enemy_id) = probe.enemy_id {
                ActorSpawn {
                    id: actor_id.clone(),
                    name: format!("Enemy {enemy_id:03}"),
                    sprite: format!("enemy_{enemy_id:03}"),
                    tile_x,
                    tile_y,
                    solid: probe.solid.unwrap_or(true),
                    tint: [225, 115, 110, 255],
                }
            } else if !act_body.is_empty() || !touch_body.is_empty() {
                ActorSpawn {
                    id: actor_id.clone(),
                    name: format!("Trigger {obj_idx:02}"),
                    sprite: "trigger".to_string(),
                    tile_x,
                    tile_y,
                    solid: false,
                    tint: [120, 210, 250, 120],
                }
            } else {
                continue;
            };

            map.actors.push(spawn);
            actor_spawns += 1;

            if !act_body.is_empty() {
                handler_blocks.insert(("activate", actor_id.clone()), act_body);
            }
            if !touch_body.is_empty() {
                handler_blocks.insert(("touch", actor_id), touch_body);
            }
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

    Ok(ExtractedEvents {
        scripts,
        npc_indices: npc_indices.into_iter().collect(),
        actor_spawns,
    })
}

struct DecompileCtx<'a> {
    ev: &'a [u8],
    bounds: LocInfo,
    valid_dialogue: &'a BTreeMap<&'a str, &'a DialogueEntry>,
    valid_maps: &'a BTreeSet<String>,
}

fn obj_slot(ev: &[u8], obj_idx: usize, slot: usize) -> usize {
    let off = 1 + obj_idx * OBJ_SLOT_TABLE_BYTES + slot * 2;
    if off + 2 > ev.len() {
        return 0;
    }
    1 + usize::from(u16::from_le_bytes([ev[off], ev[off + 1]]))
}

fn collect_fn_starts(ev: &[u8], n_objs: usize) -> Vec<usize> {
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

fn fn_range(ev: &[u8], fn_starts: &[usize], start: usize) -> Option<(usize, usize)> {
    let idx = fn_starts.binary_search(&start).ok()?;
    let end = fn_starts.get(idx + 1).copied().unwrap_or(ev.len());
    (start < end).then_some((start, end))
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

fn scan_string_table_in_slice(ev: &[u8], start: usize, end: usize) -> Option<u32> {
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

fn probe_object_init(ev: &[u8], start: usize, end: usize, bounds: LocInfo) -> InitProbe {
    let mut probe = InitProbe::default();
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        match op {
            0x57 | 0x5C | 0x62 | 0x68 | 0x6A | 0x6C | 0x6D | 0x80 => {
                probe.is_pc = true;
                break;
            }
            0x82 if ln >= 2 && probe.npc_id.is_none() => {
                probe.npc_id = Some(usize::from(ev[pos + 1]));
            }
            0x83 if ln >= 3 && probe.enemy_id.is_none() => {
                probe.enemy_id = Some(usize::from(ev[pos + 1]));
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

#[allow(clippy::too_many_arguments)]
fn decompile_slice(
    ctx: &DecompileCtx<'_>,
    start: usize,
    end: usize,
    obj_id: &str,
    str_table: &mut Option<u32>,
    is_init_only: bool,
    depth: usize,
) -> Vec<String> {
    if depth >= MAX_BRANCH_DEPTH || start >= end {
        return Vec::new();
    }

    let ev = ctx.ev;
    let indent = "  ".repeat(depth + 1);
    let mut out = Vec::new();
    let mut pos = start;

    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);

        if op == 0x00 && depth == 0 {
            break;
        }

        if op == 0xB8 && ln >= 4 && (0xC0..=0xFF).contains(&ev[pos + 3]) {
            let addr = u32::from(ev[pos + 1])
                | (u32::from(ev[pos + 2]) << 8)
                | (u32::from(ev[pos + 3]) << 16);
            *str_table = Some(addr);
            pos += ln;
            continue;
        }

        if op == 0xEA && ln >= 2 {
            let song = ev[pos + 1];
            if song == 0xFF {
                out.push(format!("{indent}stop_music()"));
            } else {
                out.push(format!("{indent}play_music(\"track_{song:02x}\")"));
            }
            pos += ln;
            continue;
        }

        if op == 0xEC && ln >= 4 {
            let cmd = ev[pos + 1];
            let arg1 = ev[pos + 2];
            if cmd == 0x10 {
                if arg1 == 0xFF {
                    out.push(format!("{indent}stop_music()"));
                } else {
                    out.push(format!("{indent}play_music(\"track_{arg1:02x}\")"));
                }
            } else if !is_init_only && matches!(cmd, 0x18..=0x1A) {
                out.push(format!("{indent}play_sfx(\"sfx_{arg1:02x}\")"));
            }
            pos += ln;
            continue;
        }

        if is_init_only {
            pos += ln;
            continue;
        }

        match op {
            0xBB | 0xC1 | 0xC2 if ln >= 2 => {
                if let Some(tbl) = *str_table {
                    let key = format!("dlg.{tbl:06x}.{:03}", ev[pos + 1]);
                    if ctx.valid_dialogue.contains_key(key.as_str()) {
                        out.push(format!("{indent}say(\"{key}\")"));
                    }
                }
            }
            0xC0 | 0xC3 | 0xC4 if ln >= 3 => {
                if let Some(tbl) = *str_table {
                    let key = format!("dlg.{tbl:06x}.{:03}", ev[pos + 1]);
                    if let Some(&entry) = ctx.valid_dialogue.get(key.as_str()) {
                        let (opt0, opt1) = extract_choice_labels(entry, ev[pos + 2]);
                        let next = pos + ln;
                        if next + 5 <= end && ev[next] == 0x12 && depth + 2 < MAX_BRANCH_DEPTH {
                            let val = ev[next + 2];
                            let cmp_op = ev[next + 3] & 0x7F;
                            let target = next + 4 + usize::from(ev[next + 4]);
                            if (cmp_op == 0x00 || cmp_op == 0x01)
                                && val <= 1
                                && target >= next + 5
                                && target <= end
                            {
                                let (then_lines, else_lines, after_branch) =
                                    decompile_two_way_branch(
                                        ctx,
                                        next + 5,
                                        target,
                                        end,
                                        obj_id,
                                        str_table,
                                        depth + 2,
                                    );
                                if then_lines.is_empty() && else_lines.is_empty() {
                                    out.push(format!("{indent}say(\"{key}\")"));
                                } else {
                                    let then_is_opt0 = (val == 0 && cmp_op == 0x00)
                                        || (val == 1 && cmp_op == 0x01);
                                    let (opt0_lines, opt1_lines) = if then_is_opt0 {
                                        (then_lines, else_lines)
                                    } else {
                                        (else_lines, then_lines)
                                    };
                                    let inner_indent = "  ".repeat(depth + 2);
                                    out.push(format!("{indent}choice(\"{key}\") {{"));
                                    out.push(format!("{inner_indent}option(\"{opt0}\") {{"));
                                    out.extend(opt0_lines);
                                    out.push(format!("{inner_indent}}}"));
                                    out.push(format!("{inner_indent}option(\"{opt1}\") {{"));
                                    out.extend(opt1_lines);
                                    out.push(format!("{inner_indent}}}"));
                                    out.push(format!("{indent}}}"));
                                }
                                pos = after_branch;
                                continue;
                            }
                        }
                        out.push(format!("{indent}say(\"{key}\")"));
                    }
                }
            }
            0x65 | 0x66 if ln >= 3 => {
                let flag_name = rom_set_flag_name(ev[pos + 1], ev[pos + 2]);
                let val = op == 0x65;
                out.push(format!("{indent}set_flag(\"{flag_name}\", {val})"));
            }
            0xCA if ln >= 2 => {
                let item_id = ev[pos + 1];
                if item_id > 0 {
                    out.push(format!("{indent}give_item(\"item_{item_id:03}\", 1)"));
                }
            }
            0xE8 if ln >= 2 => {
                out.push(format!("{indent}play_sfx(\"sfx_{:02x}\")", ev[pos + 1]));
            }
            0x90 | 0x91 => {
                let visible = op == 0x90;
                out.push(format!(
                    "{indent}set_actor_visible(\"{obj_id}\", {visible})"
                ));
            }
            0xF0 if ln >= 2 => {
                let ticks = (u16::from(ev[pos + 1]) * 4).clamp(8, 60);
                out.push(format!("{indent}fade_screen(100, {ticks})"));
            }
            0xF2 => {
                out.push(format!("{indent}fade_screen(0, 15)"));
            }
            0xF4 if ln >= 2 => {
                if ev[pos + 1] != 0 {
                    out.push(format!("{indent}screen_shake(3, 30)"));
                } else {
                    out.push(format!("{indent}screen_shake(0, 0)"));
                }
            }
            0xF8 => {
                out.push(format!("{indent}heal_party()"));
            }
            0x0F | 0x17 | 0x1B | 0x1D => {
                let dir = match op {
                    0x0F => "up",
                    0x17 => "down",
                    0x1B => "left",
                    _ => "right",
                };
                out.push(format!("{indent}face_actor(\"{obj_id}\", \"{dir}\")"));
            }
            0xA6 if ln >= 2 => {
                let dir = match ev[pos + 1] & 0x03 {
                    0 => "up",
                    1 => "down",
                    2 => "left",
                    _ => "right",
                };
                out.push(format!("{indent}face_actor(\"{obj_id}\", \"{dir}\")"));
            }
            0x96 if ln >= 3 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    out.push(format!("{indent}move_actor(\"{obj_id}\", {tx}, {ty})"));
                }
            }
            0xE7 if ln >= 3 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    out.push(format!("{indent}camera_pan({tx}, {ty}, 30)"));
                }
            }
            0xAD if ln >= 2 => {
                let ticks = u16::from(ev[pos + 1]).clamp(1, 240);
                out.push(format!("{indent}wait({ticks})"));
            }
            0xD0 | 0xD4 if ln >= 2 && ev[pos + 1] < 7 => {
                out.push(format!("{indent}add_party(\"pc_{}\")", ev[pos + 1]));
            }
            0xD1 | 0xD6 if ln >= 2 && ev[pos + 1] < 7 => {
                out.push(format!("{indent}remove_party(\"pc_{}\")", ev[pos + 1]));
            }
            0xDF..=0xE2 if ln >= 5 => {
                let dst_word = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
                let target_map = format!("loc_{:03}", dst_word & 0x01FF);
                if ctx.valid_maps.contains(&target_map) {
                    out.push(format!("{indent}warp(\"{target_map}\", \"default\")"));
                }
            }
            0xCF if ln >= 3 && ev[pos + 1] > 0 => {
                let target = pos + 2 + usize::from(ev[pos + 2]);
                if target >= pos + 3 && target <= end {
                    let (then_lines, else_lines, next_pos) = decompile_two_way_branch(
                        ctx,
                        pos + 3,
                        target,
                        end,
                        obj_id,
                        str_table,
                        depth + 1,
                    );
                    emit_conditional_block(
                        &mut out,
                        &indent,
                        &format!("has_item(\"item_{:03}\")", ev[pos + 1]),
                        then_lines,
                        else_lines,
                    );
                    pos = next_pos;
                    continue;
                }
            }
            0xD2 if ln >= 3 && ev[pos + 1] < 7 => {
                let target = pos + 2 + usize::from(ev[pos + 2]);
                if target >= pos + 3 && target <= end {
                    let (then_lines, else_lines, next_pos) = decompile_two_way_branch(
                        ctx,
                        pos + 3,
                        target,
                        end,
                        obj_id,
                        str_table,
                        depth + 1,
                    );
                    emit_conditional_block(
                        &mut out,
                        &indent,
                        &format!("in_party(\"pc_{}\")", ev[pos + 1]),
                        then_lines,
                        else_lines,
                    );
                    pos = next_pos;
                    continue;
                }
            }
            0x16 if ln >= 5 => {
                let var_lo = ev[pos + 1];
                let mask = ev[pos + 2];
                let op_flags = ev[pos + 3];
                let rel = usize::from(ev[pos + 4]);
                let target = pos + 4 + rel;

                if (op_flags & 0x7F) == 0x06
                    && mask.is_power_of_two()
                    && target >= pos + 5
                    && target <= end
                {
                    let (then_lines, else_lines, next_pos) = decompile_two_way_branch(
                        ctx,
                        pos + 5,
                        target,
                        end,
                        obj_id,
                        str_table,
                        depth + 1,
                    );
                    let flag_name = rom_test_flag_name(var_lo, mask, op_flags);
                    emit_conditional_block(
                        &mut out,
                        &indent,
                        &format!("flag(\"{flag_name}\")"),
                        then_lines,
                        else_lines,
                    );
                    pos = next_pos;
                    continue;
                }
            }
            _ => {}
        }

        pos += ln;
    }

    out
}

fn sanitize_script_string(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ")
        .replace('"', "'")
        .trim()
        .to_string()
}

fn extract_choice_labels(entry: &DialogueEntry, line_spec: u8) -> (String, String) {
    let first = usize::from((line_spec >> 2) & 0x03);
    let last = usize::from(line_spec & 0x03);
    if first < last && last < entry.lines.len() {
        let a = sanitize_script_string(&entry.lines[first]);
        let b = sanitize_script_string(&entry.lines[first + 1]);
        (
            if a.is_empty() { "Yes".to_string() } else { a },
            if b.is_empty() { "No".to_string() } else { b },
        )
    } else {
        ("Yes".to_string(), "No".to_string())
    }
}

fn decompile_two_way_branch(
    ctx: &DecompileCtx<'_>,
    branch_start: usize,
    target: usize,
    end: usize,
    obj_id: &str,
    str_table: &mut Option<u32>,
    depth: usize,
) -> (Vec<String>, Vec<String>, usize) {
    let (then_end, else_range, next_pos) =
        split_then_else_branch(ctx.ev, branch_start, target, end);
    let mut then_st = *str_table;
    let then_lines = decompile_slice(
        ctx,
        branch_start,
        then_end,
        obj_id,
        &mut then_st,
        false,
        depth,
    );
    let else_lines = if let Some((es, ee)) = else_range {
        let mut else_st = *str_table;
        decompile_slice(ctx, es, ee, obj_id, &mut else_st, false, depth)
    } else {
        Vec::new()
    };
    *str_table = then_st;
    (then_lines, else_lines, next_pos)
}

fn emit_conditional_block(
    out: &mut Vec<String>,
    indent: &str,
    cond_expr: &str,
    then_lines: Vec<String>,
    else_lines: Vec<String>,
) {
    match (then_lines.is_empty(), else_lines.is_empty()) {
        (false, false) => {
            out.push(format!("{indent}if {cond_expr} {{"));
            out.extend(then_lines);
            out.push(format!("{indent}}} else {{"));
            out.extend(else_lines);
            out.push(format!("{indent}}}"));
        }
        (false, true) => {
            out.push(format!("{indent}if {cond_expr} {{"));
            out.extend(then_lines);
            out.push(format!("{indent}}}"));
        }
        (true, false) => {
            out.push(format!("{indent}if not {cond_expr} {{"));
            out.extend(else_lines);
            out.push(format!("{indent}}}"));
        }
        (true, true) => {}
    }
}

fn split_then_else_branch(
    ev: &[u8],
    then_start: usize,
    target: usize,
    end: usize,
) -> (usize, Option<(usize, usize)>, usize) {
    let mut cursor = then_start;
    let mut last_jump: Option<(usize, usize)> = None;
    while cursor < target {
        let op = ev[cursor];
        let ln = op_len(ev, cursor, target).min(target - cursor).max(1);
        if cursor + ln == target && op == 0x10 && ln == 2 {
            let else_end = cursor + 1 + usize::from(ev[cursor + 1]);
            if else_end > target && else_end <= end {
                last_jump = Some((cursor, else_end));
            }
        }
        cursor += ln;
    }

    match last_jump {
        Some((jump_pos, else_end)) => (jump_pos, Some((target, else_end)), else_end),
        None => (target, None, target),
    }
}

fn rom_set_flag_name(b1: u8, b2: u8) -> String {
    let off = (usize::from(b1 & 0x80) << 1) | usize::from(b2);
    let bit = b1 & 0x07;
    format!("rom_7f{off:04x}_b{bit}")
}

fn rom_test_flag_name(var_lo: u8, mask: u8, op_flags: u8) -> String {
    let high = if (op_flags & 0x80) != 0 {
        0x0100
    } else {
        0x0000
    };
    let off = high | usize::from(var_lo);
    let bit = mask.trailing_zeros();
    format!("rom_7f{off:04x}_b{bit}")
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

fn op_len(ev: &[u8], pos: usize, end: usize) -> usize {
    let rem = end.saturating_sub(pos);
    if rem == 0 {
        return 1;
    }
    let op = ev[pos];
    let len = match op {
        0x2E => {
            if rem < 2 {
                1
            } else {
                let mode = ev[pos + 1] & 0xF0;
                if mode == 0x40 || mode == 0x50 {
                    6
                } else if mode == 0x80 && rem >= 5 {
                    3 + usize::from(u16::from_le_bytes([ev[pos + 3], ev[pos + 4]]))
                } else {
                    2
                }
            }
        }
        0x88 => {
            if rem < 2 {
                1
            } else {
                let b1 = ev[pos + 1];
                let mode = b1 & 0xF0;
                if b1 == 0x20 || b1 == 0x30 {
                    4
                } else if mode == 0x40 || mode == 0x50 {
                    5
                } else if mode == 0x80 && rem >= 4 {
                    2 + usize::from(u16::from_le_bytes([ev[pos + 2], ev[pos + 3]]))
                } else {
                    2
                }
            }
        }
        0x4E => {
            if rem >= 6 {
                4 + usize::from(u16::from_le_bytes([ev[pos + 4], ev[pos + 5]]))
            } else {
                6
            }
        }
        0xFF => {
            if rem >= 2 && matches!(ev[pos + 1], 0x90 | 0x97) {
                5
            } else {
                2
            }
        }
        other => usize::from(OPCODE_BASE_LENS[usize::from(other)]),
    };
    len.min(rem).max(1)
}

#[cfg(test)]
mod tests {
    use pendulum_core::{ScriptHandlerKind, ScriptProgram};
    use pendulum_schema::{MapKind, MapLayer, MapSpawn};

    use super::*;
    use crate::rom::HIROM_4MB_SIZE;
    use crate::tilesets::tests::wrap_lzss_literals;

    fn make_empty_map(id: &str, width: u16, height: u16) -> MapDef {
        MapDef {
            id: id.to_string(),
            name: id.to_string(),
            width,
            height,
            tile_size: 8,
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
            layers: vec![MapLayer {
                name: "bg1".to_string(),
                z_order: 0,
                tileset: None,
                blend: Default::default(),
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                tiles: vec![],
            }],
            collision: vec![false; usize::from(width) * usize::from(height)],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 2,
                tile_y: 2,
                facing: "down".to_string(),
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
        // obj_02: NPC 3 at metatile (14, 9) -> tile (8, 8); activate has if-else + set_flag + give_item + move + camera_pan + wait + play_sfx + add_party + warp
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
        // if flag("rom_7f0140_b1") { say(dlg.f80000.001) } else { say(dlg.f80000.000); set_flag; give_item; face; move_actor; camera_pan; wait; play_sfx; add_party; warp }
        let o2_act = ev.len();
        // then: BB 01 (2B) + 10 else_len (2B) = 4B; 0x16 target = 4 + 1 (rel byte) + 4 = 5 (rel = 0x05)
        let then_bytes: [u8; 2] = [0xBB, 0x01];
        let else_bytes: [u8; 27] = [
            0xBB, 0x00, // say(000)
            0x65, 0x81, 0x40, // set rom_7f0140_b1 = true
            0xCA, 0x02, // give_item("item_002", 1)
            0x1B, // face_actor("obj_02", "left")
            0x96, 15, 10, // move_actor("obj_02", 10, 10)
            0xE7, 16, 11, // camera_pan(12, 12, 30)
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
                RecordEntry::Value(DialogueEntry {
                    speaker: None,
                    portrait: None,
                    lines: vec![key.to_string()],
                }),
            );
        }
        let mut dialogue_tables = BTreeMap::new();
        dialogue_tables.insert("bank_f80000".to_string(), RecordTable(dialogue_entries));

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
                .contains("warp(\"loc_001\", \"default\")")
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
            0xD4, 0x01, // add_party("pc_1")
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
            RecordEntry::Value(DialogueEntry {
                speaker: Some("Oracle".to_string()),
                portrait: None,
                lines: vec![
                    "Pick an action:".to_string(),
                    "Use \"Relic\"".to_string(),
                    "Switch route".to_string(),
                ],
            }),
        );
        let mut dialogue_tables = BTreeMap::new();
        dialogue_tables.insert("bank_f80000".to_string(), RecordTable(dialogue_entries));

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
                    starting_techs: Vec::new(),
                    learnable_techs: Vec::new(),
                    starting_equipment: Vec::new(),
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
        let mut dialogue_map = BTreeMap::new();
        for (k, v) in dialogue_tables["bank_f80000"].0.clone() {
            if let RecordEntry::Value(e) = v {
                dialogue_map.insert(k, e);
            }
        }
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
}
