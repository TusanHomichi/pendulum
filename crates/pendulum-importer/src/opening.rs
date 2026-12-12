//! US v1 first-control entry. Operands come from the user's image. The offsets
//! below are into decompressed event packets, including the object-count byte.
use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{DialogueEntry, MapDef, MapSpawn, PendulumExt};

use crate::events::{ExtractedEvents, scan_string_table_in_slice};
use crate::events_mem::{decode_memory_mutation_op, op_len, rom_set_flag_name, rom_test_flag_name};
use crate::events_ops::decode_dir_byte;
use crate::export::ImportError;
use crate::maps::{LOCATION_STRIDE, LOCATION_TABLE_OFFSET, location_metatile_origin};
use crate::rom::RomImage;
use crate::text::EVENT_PTR_TABLE_OFFSET;
use crate::tilesets::decompress_snes_ptr;

const SPAWN: &str = "first_control";

// $C0:3ACA reads the destination at $7F:286C after character naming.
// The earlier transition from the new-game controller goes to the intro.
const NAMING_EVENT_PTR: usize = 0x3c_fe2b;
const WARP: usize = 0x86b;
const MOVE: usize = 0x430;
// Final turn of the lead object before control. $C0:554B reads its operand
// and $C0:5550 stores it in the object's $7E:1600 direction field.
const TURN: usize = 0x442;

fn event(rom: &RomImage, ptr: usize) -> Result<Vec<u8>, ImportError> {
    decompress_snes_ptr(rom, rom.read_u24(ptr)?)?.ok_or(ImportError::Opening("event packet"))
}

fn location_event(rom: &RomImage, record: usize) -> Result<Vec<u8>, ImportError> {
    let index = usize::from(rom.read_u16(record + 8)?);
    event(rom, EVENT_PTR_TABLE_OFFSET + index * 3)
}

pub(crate) fn route(rom: &RomImage) -> Result<Option<[usize; 2]>, ImportError> {
    if !rom.info().is_known_us_v1 {
        return Ok(None);
    }
    let naming = event(rom, NAMING_EVENT_PTR)?;
    let Some([0xdc..=0xe2, lo, hi, _, _]) = naming.get(WARP..WARP + 5) else {
        return Err(ImportError::Opening("destination"));
    };
    let location = usize::from(u16::from_le_bytes([*lo, *hi]) & 0x1ff);
    let Some([exit]) = crate::maps::read_location_exit_records(rom, location)? else {
        return Err(ImportError::Opening("exit"));
    };
    let target = usize::from(u16::from_le_bytes([exit[3], exit[4]]) & 0x1ff);
    Ok(Some([location, target]))
}

pub(crate) fn extract(
    rom: &RomImage,
    [location, index]: [usize; 2],
    maps: &mut [MapDef],
    events: &mut ExtractedEvents,
    dialogue: &BTreeMap<String, BTreeMap<String, DialogueEntry>>,
) -> Result<PendulumExt, ImportError> {
    let id = format!("loc_{location:03}");
    let map = maps
        .iter_mut()
        .find(|m| m.id == id)
        .ok_or(ImportError::Opening("map"))?;
    let record = LOCATION_TABLE_OFFSET + LOCATION_STRIDE * location;
    let origin = location_metatile_origin(rom.slice(record, LOCATION_STRIDE)?);
    let room = location_event(rom, record)?;
    let spawn = first_control_spawn(&room, origin, map.width, map.height)?;
    let controller = location_event(rom, LOCATION_TABLE_OFFSET)?;
    let body = initial_state(rom, &controller, &room, &mut events.referenced_flags)?;
    let script = events
        .scripts
        .iter_mut()
        .find(|s| Some(&s.id) == map.script.as_ref())
        .ok_or(ImportError::Opening("room script"))?;
    script.source.push_str(&format!(
        "\nhandler new_game(\"{id}\") {{\n{}\n}}\n",
        body.join("\n")
    ));
    map.spawns.push(spawn);
    let destination = format!("loc_{index:03}");
    if !map.exits.iter().any(|e| e.target_map == destination) {
        return Err(ImportError::Opening("exit target"));
    }
    let next = maps
        .iter()
        .find(|m| m.id == destination)
        .ok_or(ImportError::Opening("next map"))?;
    let script = events
        .scripts
        .iter_mut()
        .find(|s| Some(&s.id) == next.script.as_ref())
        .ok_or(ImportError::Opening("next map script"))?;
    let record = LOCATION_TABLE_OFFSET + LOCATION_STRIDE * index;
    let (_, oy) = location_metatile_origin(rom.slice(record, LOCATION_STRIDE)?);
    let packet = location_event(rom, record)?;
    // $C0:355D/3564/356B read the room's sole string-table binding.
    let table = packet
        .get(0x201..0x205)
        .and_then(|binding| scan_string_table_in_slice(binding, 0, binding.len()))
        .ok_or(ImportError::Opening("next room dialogue"))?;
    let entries = dialogue
        .get(&format!("bank_{table:06x}"))
        .ok_or(ImportError::Opening("missing dialogue table"))?;
    script.source.push_str(&row_event(
        &packet,
        table,
        oy,
        &next.id,
        next.height,
        |key| entries.contains_key(key),
        &mut events.referenced_flags,
    )?);
    Ok(PendulumExt {
        entry_map: Some(id),
        entry_spawn: Some(SPAWN.to_string()),
    })
}

// After the actor's slot-zero return, the loop at +$59D samples the lead
// object's Y metatile with $22. On this path $C0:6300 reads comparison
// mode 3. Below the threshold the body resamples Y and jumps back. At
// equality $C0:6351 reads the skip to +$5A8. Moving down, the first 8px
// cell of that 16px row is 2 * (threshold - crop origin). This observed
// loop does not use the generic decoder's interpretation of mode 3.
fn row_event(
    packet: &[u8],
    table: u32,
    oy: usize,
    map_id: &str,
    height: u16,
    valid_dialogue: impl Fn(&str) -> bool,
    flags: &mut BTreeSet<String>,
) -> Result<String, ImportError> {
    let Some([0x16, lo, mask, op, _, ..]) = packet.get(0x58e..) else {
        return Err(ImportError::Opening("actor guard"));
    };
    let Some([0x12, local, threshold, 3, 7, 0x22, 0, _, y, 0x11, 10]) = packet.get(0x59d..0x5a8)
    else {
        return Err(ImportError::Opening("actor position loop"));
    };
    let Some(
        [
            0xbb,
            first,
            0xc8,
            0xc0..=0xc6,
            0x65,
            bank,
            offset,
            0xbb,
            second,
            0xbb,
            third,
        ],
    ) = packet.get(0x5ac..0x5b7)
    else {
        return Err(ImportError::Opening("actor interaction"));
    };
    // This $C8 selects a name prompt, not a shop. $C0:376B dispatches
    // through $0125 and $C2:E38D writes the name before $C0:6BA0 sets
    // the flag. Keep the imported default name on the first-control route.
    let flag = rom_set_flag_name(*bank, *offset);
    if ![first, second, third]
        .iter()
        .all(|index| valid_dialogue(&format!("dlg.{table:06x}.{index:03}")))
    {
        return Err(ImportError::Opening("missing dialogue entry"));
    }
    if local != y
        || *op & 0x7f != 6
        || !mask.is_power_of_two()
        || rom_test_flag_name(*lo, *mask, *op) != flag
    {
        return Err(ImportError::Opening("actor condition"));
    }
    let row = usize::from(*threshold)
        .checked_sub(oy)
        .map(|v| v * 2)
        .filter(|&v| v < usize::from(height))
        .ok_or(ImportError::Opening("actor row"))?;
    flags.insert(flag.clone());
    Ok(format!(
        r#"
handler enter_row("{map_id}", {row}) {{
  if not flag("{flag}") {{
    say("dlg.{table:06x}.{first:03}")
    set_flag("{flag}", true)
    say("dlg.{table:06x}.{second:03}")
    say("dlg.{table:06x}.{third:03}")
  }}
}}
"#
    ))
}

fn first_control_spawn(
    room: &[u8],
    (ox, oy): (usize, usize),
    width: u16,
    height: u16,
) -> Result<MapSpawn, ImportError> {
    // The warp lands before the scripted walk. At handoff the lead object's
    // feet ($7E:1800/$1880 + $0197) occupy the lower right 8px cell of the
    // final move's 16px metatile. MapSpawn stores cells, not subpixels.
    let Some([0x96, mx, my]) = room.get(MOVE..MOVE + 3) else {
        return Err(ImportError::Opening("player placement"));
    };
    let Some([0xa6, facing]) = room.get(TURN..TURN + 2) else {
        return Err(ImportError::Opening("player facing"));
    };
    let cell = |coord: u8, origin: usize, limit: u16| {
        usize::from(coord)
            .checked_sub(origin)
            .map(|v| (v * 2 + 1) as u16)
            .filter(|&v| v < limit)
            .ok_or(ImportError::Opening("spawn bounds"))
    };
    Ok(MapSpawn {
        id: SPAWN.into(),
        tile_x: cell(*mx, ox, width)?,
        tile_y: cell(*my, oy, height)?,
        facing: decode_dir_byte(*facing).into(),
    })
}

fn initial_state(
    rom: &RomImage,
    controller: &[u8],
    room: &[u8],
    flags: &mut BTreeSet<String>,
) -> Result<Vec<String>, ImportError> {
    // $C2:804D stores the default new-game menu selection at $7F:0061.
    let [0xa9, selection, 0x8f, lo, hi, 0x7f] = rom.slice(0x02_804b, 6)? else {
        return Err(ImportError::Opening("menu selection"));
    };
    let mut body = vec![format!(
        "  set_var(\"rom_7f{hi:02x}{lo:02x}\", {selection})"
    )];

    // $C0:689A copies the three-byte wallet from the event's inline block.
    let Some([0x4e, 0x53, 0x2c, 0x7e, 5, 0, a, b, c]) = controller.get(0xba..0xc3) else {
        return Err(ImportError::Opening("wallet"));
    };
    let gold = u32::from_le_bytes([*a, *b, *c, 0]);
    body.push(format!("  give_gold({gold})"));

    // $C0:6806 stores a word into two adjacent story bytes. Emit each
    // independently so that flag updates use the same addresses as WRAM.
    let Some([0x4b, lo, hi, 0x7f, a, b]) = controller.get(0xc3..0xc9) else {
        return Err(ImportError::Opening("story word"));
    };
    let address = u16::from_le_bytes([*lo, *hi]);
    if address >= 0x1ff {
        return Err(ImportError::Opening("story word bounds"));
    }
    for (offset, byte) in [(address, a), (address + 1, b)] {
        body.push(format!("  set_var(\"rom_7f{offset:04x}\", {byte})"));
    }
    // Remaining observed writes before control, in execution order.
    for (packet, pos, opcode) in [
        (controller, 0xc9, 0x4a),
        (controller, 0xde, 0x65),
        (room, 0x792, 0x65),
        (room, 0x668, 0x5a),
    ] {
        if packet.get(pos) != Some(&opcode) {
            return Err(ImportError::Opening("story command"));
        }
        let line =
            decode_memory_mutation_op(packet, pos, op_len(packet, pos, packet.len()), "  ", flags)
                .ok_or(ImportError::Opening("story operands"))?;
        body.push(line);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossing_uses_the_cropped_row_and_the_flag_tested_by_the_actor() {
        let mut packet = vec![0; 0x5b7];
        packet[0x58e..0x593].copy_from_slice(&[0x16, 29, 8, 6, 6]);
        packet[0x59d..0x5a8].copy_from_slice(&[0x12, 12, 7, 3, 7, 0x22, 0, 11, 12, 0x11, 10]);
        packet[0x5ac..].copy_from_slice(&[0xbb, 5, 0xc8, 0xc4, 0x65, 3, 29, 0xbb, 6, 0xbb, 7]);
        let mut flags = BTreeSet::new();
        let source = row_event(&packet, 0xc12345, 5, "hall", 12, |_| true, &mut flags).unwrap();
        assert!(source.contains(r#"enter_row("hall", 4)"#));
        assert!(flags.contains("rom_7f001d_b3"));
        let first = source.find("dlg.c12345.005").unwrap();
        let write = source.find("set_flag").unwrap();
        assert!(first < write && write < source.find("dlg.c12345.006").unwrap());
        assert!(row_event(&packet, 0xc12345, 5, "hall", 4, |_| true, &mut flags).is_err());
        assert!(
            row_event(
                &packet,
                0xc12345,
                5,
                "hall",
                12,
                |k| !k.ends_with(".006"),
                &mut flags
            )
            .is_err()
        );
        packet[0x5af] = 2;
        assert!(row_event(&packet, 0xc12345, 5, "hall", 12, |_| true, &mut flags).is_err());
        packet[0x5af] = 0xc4;
        packet[0x590] = 4;
        assert!(row_event(&packet, 0xc12345, 5, "hall", 12, |_| true, &mut flags).is_err());
    }

    #[test]
    fn placement_uses_the_last_turn_and_cropped_room_coordinates() {
        let mut room = vec![0; TURN + 2];
        room[MOVE..MOVE + 5].copy_from_slice(&[0x96, 7, 9, 0xa6, 1]);
        room[TURN..].copy_from_slice(&[0xa6, 2]);
        let spawn = first_control_spawn(&room, (5, 6), 8, 8).unwrap();
        assert_eq!((spawn.tile_x, spawn.tile_y), (5, 7));
        assert_eq!(spawn.facing, "left");
        assert!(first_control_spawn(&room, (8, 6), 8, 8).is_err());
        assert!(first_control_spawn(&room, (5, 6), 8, 7).is_err());
        assert!(first_control_spawn(&room[..TURN], (5, 6), 8, 8).is_err());
    }

    #[test]
    fn opening_commands_read_the_operands_and_preserve_both_bytes_of_the_word() {
        let mut bytes = vec![0; 4 * 1024 * 1024];
        bytes[0x02804b..0x028051].copy_from_slice(&[0xa9, 7, 0x8f, 9, 1, 0x7f]);
        let rom = RomImage::from_bytes(bytes).unwrap();
        let mut menu = vec![0; 0xe1];
        menu[0xba..0xc3].copy_from_slice(&[0x4e, 0x53, 0x2c, 0x7e, 5, 0, 3, 2, 1]);
        menu[0xc3..0xc9].copy_from_slice(&[0x4b, 0xff, 0, 0x7f, 42, 37]);
        menu[0xc9..0xce].copy_from_slice(&[0x4a, 11, 0, 0x7f, 55]);
        menu[0xde..].copy_from_slice(&[0x65, 1, 12]);
        let mut room = vec![0; 0x795];
        room[0x792..].copy_from_slice(&[0x65, 3, 8]);
        room[0x668..0x66a].copy_from_slice(&[0x5a, 19]);
        let mut flags = BTreeSet::new();
        let commands = initial_state(&rom, &menu, &room, &mut flags).unwrap();
        assert_eq!(commands[0], r#"  set_var("rom_7f0109", 7)"#);
        assert_eq!(commands[1], "  give_gold(66051)");
        assert_eq!(commands[2], r#"  set_var("rom_7f00ff", 42)"#);
        assert_eq!(commands[3], r#"  set_var("rom_7f0100", 37)"#);
        assert_eq!(commands[4], r#"  set_var("rom_7f000b", 55)"#);
        assert_eq!(flags.len(), 2);
        assert_eq!(commands[7], r#"  set_var("rom_7f0000", 19)"#);
        menu[0xc5] = 1;
        assert!(initial_state(&rom, &menu, &room, &mut flags).is_err());
    }
}
