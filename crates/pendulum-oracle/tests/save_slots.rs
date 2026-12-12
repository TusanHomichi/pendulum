use pendulum_oracle::{
    SRAM_DUMP_SIZE, WRAM_DUMP_SIZE, parse_sram_slot_checkpoint, parse_wram_checkpoint,
};

// Construct both views independently of the decoder constants. Leave adjacent
// slots erased so a wrong stride or an offset taken from live RAM is visible.
#[test]
fn a_saved_slot_matches_live_state_at_the_save() {
    for slot in 0..3 {
        let mut live = vec![0; WRAM_DUMP_SIZE];
        let mut battery = vec![0xff; SRAM_DUMP_SIZE];
        let save = &mut battery[slot * 0xa00..(slot + 1) * 0xa00];
        save.fill(0);

        let location = [0x34 + slot as u8, 1];
        live[0x100..0x102].copy_from_slice(&location);
        save[0x5f3..0x5f5].copy_from_slice(&location);
        let party = [4, 0, 6];
        live[0x2980..0x2983].copy_from_slice(&party);
        save[0x580..0x583].copy_from_slice(&party);
        let gold = [9, 8, 7];
        live[0x2c53..0x2c56].copy_from_slice(&gold);
        save[0x5e0..0x5e3].copy_from_slice(&gold);

        for index in 0..7 {
            let start = 0x50 * index;
            let mut record = [0u8; 0x50];
            record[18] = index as u8 + 1;
            record[19..22].copy_from_slice(&[2, 4, 6]);
            live[0x2600 + start..0x2650 + start].copy_from_slice(&record);
            save[0x200 + start..0x250 + start].copy_from_slice(&record);
        }
        for (index, value) in [(0, 3), (0x123, 4), (0x1ff, 0x80)] {
            live[0x10000 + index] = value;
            save[0x603 + index] = value;
        }

        let expected = parse_wram_checkpoint("save", &live).unwrap();
        let actual = parse_sram_slot_checkpoint("save", &battery, slot).unwrap();
        assert_eq!(actual, expected, "slot {slot}");
    }
}

#[test]
fn an_erased_slot_is_not_a_checkpoint() {
    let mut battery = vec![0xff; SRAM_DUMP_SIZE];
    battery[0] = 0;
    assert!(parse_sram_slot_checkpoint("empty", &battery, 1).is_err());
}
