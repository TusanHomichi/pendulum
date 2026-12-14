use super::*;
use crate::campaign::{extract_overworld_and_eras, tests::write_synthetic_bank06_overworld};
use crate::rom::HIROM_4MB_SIZE;
use crate::test_lzss::wrap_lzss_literals;
use pendulum_schema::Rgba8;

fn encode_pal_copy(kf_slot: u16, subpal: u8, speed: u8) -> [u8; 6] {
    let addr = 0xC000u16 + kf_slot * 32;
    let [lo, hi] = addr.to_le_bytes();
    [0x04, lo, hi, 0x7E, subpal, speed]
}

fn encode_pause_wait_call(delay: u8, sub_addr: u16) -> [u8; 6] {
    let [lo, hi] = sub_addr.to_le_bytes();
    [0x0D, 0x22, delay, 0x36, lo, hi]
}

fn encode_jmp(target_addr: u16) -> [u8; 3] {
    let [lo, hi] = target_addr.wrapping_sub(1).to_le_bytes();
    [0x1A, lo, hi]
}

fn encode_spawn(target_addr: u16) -> [u8; 4] {
    let [lo, hi] = target_addr.to_le_bytes();
    [0x09, lo, hi, 0x7F]
}

fn synth_kf_bank(subpal_count: usize) -> Vec<u8> {
    let mut raw = vec![0u8; subpal_count * OVERWORLD_SUBPAL_BYTES];
    for slot in 0..subpal_count {
        // Color 1 of each synthetic subpalette encodes a distinct 5-bit RGB signature.
        let r5 = ((slot + 1) * 3) as u16 & 0x1F;
        let g5 = ((slot + 2) * 5) as u16 & 0x1F;
        let b5 = ((slot + 3) * 7) as u16 & 0x1F;
        let bgr = r5 | (g5 << 5) | (b5 << 10);
        let off = slot * OVERWORLD_SUBPAL_BYTES + 2;
        raw[off..off + 2].copy_from_slice(&bgr.to_le_bytes());
    }
    raw
}

fn write_era0_kf_and_script(bytes: &mut [u8], kf_raw: &[u8], script_raw: &[u8]) {
    // Populate hdr[11] = 5 (keyframe bank slot) and hdr[22] = 0 (script slot).
    bytes[0x06_FD10 + 11] = 5;
    bytes[0x06_FD10 + 22] = 0;

    let kf_lz = wrap_lzss_literals(kf_raw);
    bytes[0x3E_A000..0x3E_A000 + kf_lz.len()].copy_from_slice(&kf_lz);
    bytes[OVERWORLD_PALETTES_OFFSET + 5 * 3..OVERWORLD_PALETTES_OFFSET + 5 * 3 + 3]
        .copy_from_slice(&[0x00, 0xA0, 0xFE]);

    let scr_lz = wrap_lzss_literals(script_raw);
    bytes[0x3E_B000..0x3E_B000 + scr_lz.len()].copy_from_slice(&scr_lz);
    bytes[OVERWORLD_SCRIPTS_OFFSET..OVERWORLD_SCRIPTS_OFFSET + 3]
        .copy_from_slice(&[0x00, 0xB0, 0xFE]);
}

#[test]
fn extracts_pause_aware_overworld_keyframe_loop_with_exact_delay_and_frames() {
    let mut bytes = vec![0u8; HIROM_4MB_SIZE];
    write_synthetic_bank06_overworld(&mut bytes);

    // Build a synthetic Bank $C2 script at $7F:0400:
    // - Entry ($0400): init ops + BCLR skip + SPAWN $0430 + BSET-gated SPAWN $0490 + KILL_TASK ($52)
    // - Wait sub ($0420): pause-aware wait subroutine
    // - Task A ($0430): WAIT 9; 4-frame subpal 2 loop (interval 10)
    // - Gated Task B ($0490): behind BSET $1BA7 & $01 (must not be extracted on default entry)
    let mut scr = vec![0x00u8; 0xB0];
    let mut p = 0usize;
    scr[p] = 0x00;
    p += 1;
    scr[p..p + 4].copy_from_slice(&[0x13, 0x45, 0x00, 0x02]);
    p += 4;
    // BCLR ($0104 & $80) -> skip next 3-byte JMP (+8 from here)
    scr[p..p + 5].copy_from_slice(&[0x27, 0x04, 0x01, 0x80, 8]);
    p += 5;
    scr[p..p + 3].copy_from_slice(&encode_jmp(0x0490));
    p += 3;
    scr[p..p + 4].copy_from_slice(&encode_spawn(0x0430));
    p += 4;
    // BSET ($1BA7 & $01) -> jump to $0490 if story flag set (not taken under default 0)
    scr[p..p + 5].copy_from_slice(&[0x26, 0xA7, 0x1B, 0x01, 0x60]);
    p += 5;
    scr[p] = 0x52; // KILL_TASK

    // Pause-aware wait subroutine at $0420 (offset 0x20).
    write_wait(&mut scr, 0x20);

    // Task A at $0430 (offset 0x30): WAIT 9, then 4 keyframes on subpal 2 with delay 10.
    let mut t = 0x30usize;
    scr[t..t + 2].copy_from_slice(&[0x38, 9]);
    t += 2;
    let loop_head = 0x0400u16 + t as u16;
    for slot in 0..4u16 {
        scr[t..t + 6].copy_from_slice(&encode_pal_copy(slot, 2, 0));
        t += 6;
        scr[t..t + 6].copy_from_slice(&encode_pause_wait_call(10, 0x0420));
        t += 6;
    }
    scr[t..t + 3].copy_from_slice(&encode_jmp(loop_head));

    // Story-gated task at $0490 (offset 0x90) that must NOT be extracted.
    let mut g = 0x90usize;
    for slot in 0..2u16 {
        scr[g..g + 6].copy_from_slice(&encode_pal_copy(slot, 3, 0));
        g += 6;
        scr[g..g + 2].copy_from_slice(&[0x38, 8]);
        g += 2;
    }
    scr[g..g + 3].copy_from_slice(&encode_jmp(0x0490));

    let kf_raw = synth_kf_bank(4);
    write_era0_kf_and_script(&mut bytes, &kf_raw, &scr);

    let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
    let mut indoor = Vec::new();
    let ow = extract_overworld_and_eras(&rom, &mut indoor).expect("extract overworld");
    let pal = &ow.palettes[0];

    assert!(pal.reset_on_map_enter);
    assert_eq!(pal.keyframes.len(), 1);
    let anim = &pal.keyframes[0];
    assert_eq!(anim.start_index, 32);
    assert_eq!(anim.interval_ticks, 10);
    assert_eq!(anim.initial_delay_ticks, 10);
    assert_eq!(anim.frames.len(), 4);

    let expected_c1: Vec<Rgba8> = (0..4)
        .map(|slot| decode_palette_bgr555(&kf_raw[slot * 32..(slot + 1) * 32], false)[1])
        .collect();
    for (i, &c) in expected_c1.iter().enumerate() {
        assert_eq!(anim.frames[i][1], c);
    }

    // Verify exact end-to-end timing through `eval_cycled_palette`.
    assert_eq!(
        pendulum_core::eval_cycled_palette(pal, 0)[33],
        pal.colors[33]
    );
    assert_eq!(
        pendulum_core::eval_cycled_palette(pal, 9)[33],
        pal.colors[33]
    );
    assert_eq!(
        pendulum_core::eval_cycled_palette(pal, 10)[33],
        expected_c1[0]
    );
    assert_eq!(
        pendulum_core::eval_cycled_palette(pal, 20)[33],
        expected_c1[1]
    );
    assert_eq!(
        pendulum_core::eval_cycled_palette(pal, 56)[33],
        expected_c1[0]
    );
    assert_eq!(
        pendulum_core::eval_cycled_palette(pal, 98)[33],
        expected_c1[0]
    );
    assert_eq!(
        pendulum_core::eval_cycled_palette(pal, 123)[33],
        expected_c1[3]
    );
    assert_eq!(
        pendulum_core::eval_cycled_palette(pal, 165)[33],
        expected_c1[3]
    );
}

#[test]
fn extracts_direct_wait_and_multi_task_ping_pong_loops() {
    let mut bytes = vec![0u8; HIROM_4MB_SIZE];
    write_synthetic_bank06_overworld(&mut bytes);

    let mut scr = vec![0x00u8; 0x90];
    let mut p = 0usize;
    scr[p..p + 4].copy_from_slice(&encode_spawn(0x0420));
    p += 4;
    scr[p..p + 4].copy_from_slice(&encode_spawn(0x0450));
    p += 4;
    scr[p] = 0x52;

    // Task 1 at $0420: no pre-wait (`initial_delay_ticks = 1`), direct WAIT 8, 4 frames on subpal 7.
    let mut t1 = 0x20usize;
    for slot in 0..4u16 {
        scr[t1..t1 + 6].copy_from_slice(&encode_pal_copy(slot, 7, 0));
        t1 += 6;
        scr[t1..t1 + 2].copy_from_slice(&[0x38, 8]);
        t1 += 2;
    }
    scr[t1..t1 + 3].copy_from_slice(&encode_jmp(0x0420));

    // Task 2 at $0450: WAIT 3 (`initial_delay_ticks = 4`), direct WAIT 6, ping-pong [4, 5, 6, 5] on subpal 4.
    let mut t2 = 0x50usize;
    scr[t2..t2 + 2].copy_from_slice(&[0x38, 3]);
    t2 += 2;
    let head2 = 0x0400u16 + t2 as u16;
    for slot in [4u16, 5, 6, 5] {
        scr[t2..t2 + 6].copy_from_slice(&encode_pal_copy(slot, 4, 0));
        t2 += 6;
        scr[t2..t2 + 2].copy_from_slice(&[0x38, 6]);
        t2 += 2;
    }
    scr[t2..t2 + 3].copy_from_slice(&encode_jmp(head2));

    let kf_raw = synth_kf_bank(7);
    write_era0_kf_and_script(&mut bytes, &kf_raw, &scr);

    let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
    let mut indoor = Vec::new();
    let ow = extract_overworld_and_eras(&rom, &mut indoor).expect("extract overworld");
    let pal = &ow.palettes[0];

    assert!(pal.reset_on_map_enter);
    assert_eq!(pal.keyframes.len(), 2);
    assert_eq!(
        (
            pal.keyframes[0].start_index,
            pal.keyframes[0].interval_ticks,
            pal.keyframes[0].initial_delay_ticks,
            pal.keyframes[0].frames.len()
        ),
        (112, 8, 1, 4)
    );
    assert_eq!(
        (
            pal.keyframes[1].start_index,
            pal.keyframes[1].interval_ticks,
            pal.keyframes[1].initial_delay_ticks,
            pal.keyframes[1].frames.len()
        ),
        (64, 6, 4, 4)
    );
    assert_eq!(pal.keyframes[1].frames[1], pal.keyframes[1].frames[3]);
}

#[test]
fn rejects_unsupported_fade_obj_nonuniform_broken_loop_and_oob_palette_tasks() {
    let kf_raw = synth_kf_bank(4);
    let build_case = |task_bytes: &[u8]| -> Option<PaletteKeyframeAnim> {
        let mut scr = vec![0x00u8; 0x60];
        scr[0..4].copy_from_slice(&encode_spawn(0x0420));
        scr[4] = 0x52;
        scr[0x20..0x20 + task_bytes.len()].copy_from_slice(task_bytes);
        parse_overworld_palette_task(&scr, &kf_raw, 0x0420)
    };

    // Baseline valid 2-frame loop (positive control).
    let mut valid = Vec::new();
    valid.extend_from_slice(&encode_pal_copy(0, 2, 0));
    valid.extend_from_slice(&[0x38, 10]);
    valid.extend_from_slice(&encode_pal_copy(1, 2, 0));
    valid.extend_from_slice(&[0x38, 10]);
    valid.extend_from_slice(&encode_jmp(0x0420));
    assert!(build_case(&valid).is_some());

    // Mutation 1: fade speed != 0 -> rejected.
    let mut fade = valid.clone();
    fade[5] = 2;
    assert!(build_case(&fade).is_none());

    // Mutation 2: OBJ subpalette (>= 8) -> rejected.
    let mut obj_subpal = valid.clone();
    obj_subpal[4] = 10;
    obj_subpal[12] = 10;
    assert!(build_case(&obj_subpal).is_none());

    // Mutation 3: non-uniform frame delays (10 vs 8) -> rejected.
    let mut nonuniform = valid.clone();
    nonuniform[15] = 8;
    assert!(build_case(&nonuniform).is_none());

    // Mutation 4: zero delay -> rejected.
    let mut zero_delay = valid.clone();
    zero_delay[7] = 0;
    assert!(build_case(&zero_delay).is_none());

    // Mutation 5: broken loop jump target -> rejected.
    let mut broken_jmp = valid.clone();
    let end = broken_jmp.len();
    broken_jmp[end - 3..end].copy_from_slice(&encode_jmp(0x0426));
    assert!(build_case(&broken_jmp).is_none());

    // Mutation 6: out-of-bounds $7E:C000 keyframe slot -> rejected.
    let mut oob_slot = valid.clone();
    oob_slot[0..6].copy_from_slice(&encode_pal_copy(4, 2, 0));
    assert!(build_case(&oob_slot).is_none());

    // Control: default synthetic ROM with skipped hdr[11]/hdr[22] emits no keyframes and no opt-in.
    let mut bytes = vec![0u8; HIROM_4MB_SIZE];
    write_synthetic_bank06_overworld(&mut bytes);
    let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
    let mut indoor = Vec::new();
    let ow = extract_overworld_and_eras(&rom, &mut indoor).expect("extract overworld");
    assert!(ow.palettes[0].keyframes.is_empty());
    assert!(!ow.palettes[0].reset_on_map_enter);
}

fn write_wait(script: &mut [u8], start: usize) {
    // Encode both relative branches against the label of the WAIT.
    let mut code = Vec::new();
    code.extend([0x38, 1]);
    let pause_delta = -(code.len() as i8);
    let [lo, hi] = STATUS.to_le_bytes();
    code.extend([0x26, lo, hi, PAUSED, pause_delta as u8]);
    let countdown_delta = -(code.len() as i8);
    code.extend([0x1b, WAIT_COUNTER, countdown_delta as u8]);
    code.push(0x37);
    script[start..start + code.len()].copy_from_slice(&code);
}

#[test]
fn rejects_partial_unknown_and_cyclic_entries_before_using_any_spawn() {
    let target = SCRIPT_BASE + 0x66;
    let mut script = encode_spawn(target).to_vec();
    let mut with = |suffix: &[u8]| {
        script.truncate(4);
        script.extend_from_slice(suffix);
        entry_spawns(&script)
    };
    assert_eq!(with(&[0x52]), Some(vec![target]));
    assert_eq!(with(&[0x38, 2, 0x09, 1, 2, 0x7f]), Some(vec![target]));
    assert_eq!(with(&[0x38, 0, 0x52]), None);
    assert_eq!(with(&[0x13, 0x52]), None);
    assert_eq!(with(&[0x53, 0x52]), None);
    assert_eq!(with(&encode_jmp(SCRIPT_BASE)), None);
    assert_eq!(with(&[0x27, 0, 0, 1, 0x80]), None);
}

#[test]
fn pause_timer_requires_the_status_bit_and_both_back_edges() {
    let mut script = vec![0; 64];
    let start = 25;
    write_wait(&mut script, start);
    script[..6].copy_from_slice(&encode_pause_wait_call(13, SCRIPT_BASE + start as u16));
    let delay = |script: &[u8]| {
        Task {
            script,
            pc: SCRIPT_BASE,
        }
        .delay()
    };
    assert_eq!(delay(&script), Some(13));
    for field in [1, 2, 3, 5, 6, 8, 9, 10] {
        let mut bad = script.clone();
        bad[start + field] ^= 1;
        assert_eq!(delay(&bad), None, "corrupt wait field {field}");
    }
}
