use pendulum_schema::{BlendMode, LayerDriftClock, LayerScrollOrigin};

use super::*;
use crate::campaign::{extract_overworld_and_eras, tests::write_synthetic_bank06_overworld};
use crate::overworld_bank06::{OVERWORLD_ERA_HDRS_OFFSET, OVERWORLD_SCRIPTS_OFFSET};
use crate::rom::HIROM_4MB_SIZE;
use crate::test_lzss::wrap_lzss_literals;

fn write_snes_ptr(bytes: &mut [u8], table_off: usize, slot: usize, snes_ptr: u32) {
    let off = table_off + slot * 3;
    bytes[off] = (snes_ptr & 0xFF) as u8;
    bytes[off + 1] = ((snes_ptr >> 8) & 0xFF) as u8;
    bytes[off + 2] = ((snes_ptr >> 16) & 0xFF) as u8;
}

/// Encodes a synthetic Bank `$C2` `IntervalStep` routine with exact pause gate and camera coupling.
fn encode_interval_step_task(
    step_x_dec: bool,
    mask_x: u16,
    step_y_inc: bool,
    mask_y: u16,
    shared_block: bool,
) -> Vec<u8> {
    let mut body = vec![0xC2, 0x20, 0xA6, 0x4E, 0xFE, 0x22, 0x00];
    let op_x = if step_x_dec { 0xC6 } else { 0xE6 };
    let op_y = if step_y_inc { 0xE6 } else { 0xC6 };
    if shared_block {
        let [mlo, mhi] = mask_x.to_le_bytes();
        body.extend_from_slice(&[
            0xBD, 0x22, 0x00, 0x29, mlo, mhi, 0xD0, 4, op_x, 0x24, op_y, 0x2A,
        ]);
    } else {
        let [mxlo, mxhi] = mask_x.to_le_bytes();
        body.extend_from_slice(&[0xBD, 0x22, 0x00, 0x29, mxlo, mxhi, 0xD0, 2, op_x, 0x24]);
        let [mylo, myhi] = mask_y.to_le_bytes();
        body.extend_from_slice(&[0xBD, 0x22, 0x00, 0x29, mylo, myhi, 0xD0, 2, op_y, 0x2A]);
    }
    body.extend_from_slice(&CAM_DELTA_COUPLING);
    body.extend_from_slice(&[0x9C, 0xF1, 0x1B, 0x9C, 0xF3, 0x1B]);
    let mut out = vec![0xAD, 0x94, 0x02, 0x89, 0x10, 0xD0, body.len() as u8];
    out.extend_from_slice(&body);
    out.extend_from_slice(&[0x18, 0x60]);
    out
}

/// Encodes a synthetic Bank `$C2` `$0F38` 16.16 fixed-point drift routine.
fn encode_fixed_point_task(vel_x: i32, vel_y: i32) -> Vec<u8> {
    let vx = vel_x as u32;
    let vy = vel_y as u32;
    let vx_lo = (vx & 0xFFFF) as u16;
    let vx_hi = (vx >> 16) as u16;
    let vy_lo = (vy & 0xFFFF) as u16;
    let vy_hi = (vy >> 16) as u16;

    let mut init = vec![0xFE, 0x02, 0x00];
    for (slot, val) in [
        (0x001Au16, vx_lo),
        (0x001Cu16, vx_hi),
        (0x001Eu16, vy_lo),
        (0x0020u16, vy_hi),
    ] {
        let [slo, shi] = slot.to_le_bytes();
        if val == 0 {
            init.extend_from_slice(&[0x9E, slo, shi]);
        } else {
            let [vlo, vhi] = val.to_le_bytes();
            init.extend_from_slice(&[0xA9, vlo, vhi, 0x9D, slo, shi]);
        }
    }

    let mut body = vec![
        0xA6,
        0x4E,
        0xBD,
        0x02,
        0x00,
        0xC2,
        0x20,
        0xD0,
        init.len() as u8,
    ];
    body.extend_from_slice(&init);
    body.extend_from_slice(&[
        0xA5, 0x24, 0x9D, 0x14, 0x00, 0xA5, 0x2A, 0x9D, 0x18, 0x00, 0x20, 0x38, 0x0F, 0xBD, 0x14,
        0x00, 0x85, 0x24, 0xBD, 0x18, 0x00, 0x85, 0x2A,
    ]);
    body.extend_from_slice(&CAM_DELTA_COUPLING);
    body.extend_from_slice(&[0x9C, 0xF1, 0x1B, 0x9C, 0xF3, 0x1B]);
    let mut out = vec![0xAD, 0x94, 0x02, 0x89, 0x10, 0xD0, body.len() as u8];
    out.extend_from_slice(&body);
    out.extend_from_slice(&[0x18, 0x60]);
    out
}

/// Test 1 — SNES `2x(32x32)` screenblock decode vs row-major counterexample.
#[test]
fn test_1_snes_64x32_screenblock_decode_vs_row_major_counterexample() {
    let mut words = vec![0u16; OVERWORLD_BG3_MAP_WORDS];
    // Unique marker tile at screenblock 1 (tx=35, ty=2) -> word index 1024 + 2*32 + 3 = 1091.
    // Word 0x3123: tile=(0x123)+1=0x124, palette=4, high_priority=true, flip_x=false, flip_y=false.
    let src_idx = 1024 + 2 * 32 + 3;
    assert_eq!(src_idx, 1091);
    words[src_idx] = 0x3123;

    let decoded = decode_snes_64x32_screenblocks(&words).expect("decode 2048 words");
    let expected_cell = decode_bg_word(0x3123);
    assert_eq!(expected_cell.tile, 0x0124);
    assert_eq!(expected_cell.palette, 4);
    assert!(expected_cell.high_priority);
    assert!(!expected_cell.flip_x && !expected_cell.flip_y);

    // Row-major destination (tx=35, ty=2) -> index 2*64 + 35 = 163.
    assert_eq!(decoded[2 * 64 + 35], expected_cell);
    // Counterexample: naive row-major indexing puts word 1091 at (tx=3, ty=17) -> index 1091.
    assert_eq!(words[17 * 64 + 3], 0x3123);
    assert_eq!(decoded[17 * 64 + 3].tile, 0);

    // Wrong word counts fail closed.
    assert!(decode_snes_64x32_screenblocks(&words[..2047]).is_none());
    assert!(decode_snes_64x32_screenblocks(&[0u16; 2049]).is_none());
}

/// Test 2 — `TM` mask gating, `CGADSUB` blend decode, `hdr[8]`/`hdr[20]` skip bits,
/// and Bank `$C2` drift decode across synthetic Bank `$06` eras.
#[test]
fn test_2_tm_mask_gating_cgadsub_blend_and_drift_decode_across_eras() {
    let mut bytes = vec![0u8; HIROM_4MB_SIZE];
    write_synthetic_bank06_overworld(&mut bytes);

    // Shared 2bpp BG3 graphics chunk (slot 10 -> file 0x3E_B000, SNES 0xFE_B000): 4 tiles.
    let mut bg3_gfx = vec![0u8; 4 * 16];
    bg3_gfx[16] = 0xFF; // tile 1: bp0=0xFF -> index 1
    bg3_gfx[32] = 0xAA;
    bg3_gfx[33] = 0x55; // tile 2: alternating indices 1 and 2
    let gfx_lz = wrap_lzss_literals(&bg3_gfx);
    bytes[0x3E_B000..0x3E_B000 + gfx_lz.len()].copy_from_slice(&gfx_lz);
    write_snes_ptr(&mut bytes, OVERWORLD_GFX_PTRS_OFFSET, 10, 0xFE_B000);

    // Shared 64x32 SNES screenblock tilemap (slot 0 -> file 0x3E_C000, SNES 0xFE_C000):
    // marker at screenblock 1 (tx=35, ty=2) -> word 1091 = 0x3001 (tile 2, pal 4, high prio).
    let mut bg3_map = vec![0u8; OVERWORLD_BG3_MAP_BYTES];
    let marker_off = (1024 + 2 * 32 + 3) * 2;
    bg3_map[marker_off..marker_off + 2].copy_from_slice(&0x3001u16.to_le_bytes());
    let map_lz = wrap_lzss_literals(&bg3_map);
    bytes[0x3E_C000..0x3E_C000 + map_lz.len()].copy_from_slice(&map_lz);
    write_snes_ptr(&mut bytes, OVERWORLD_BG3_MAPS_OFFSET, 0, 0xFE_C000);

    // Install Bank $C2 drift routines at synthetic addresses + one non-BG3 task.
    let interval_a = encode_interval_step_task(true, 0x0003, true, 0x0007, false);
    bytes[BANK_C2_BASE + 0x7500..BANK_C2_BASE + 0x7500 + interval_a.len()]
        .copy_from_slice(&interval_a);
    let interval_b = encode_interval_step_task(true, 0x0003, true, 0x0003, true);
    bytes[BANK_C2_BASE + 0x7560..BANK_C2_BASE + 0x7560 + interval_b.len()]
        .copy_from_slice(&interval_b);
    let fp_task = encode_fixed_point_task(0xFFFC_8931u32 as i32, 0x0002_0000);
    bytes[BANK_C2_BASE + 0x7600..BANK_C2_BASE + 0x7600 + fp_task.len()].copy_from_slice(&fp_task);
    // Non-BG3 native task (no pause gate, returns immediately).
    bytes[BANK_C2_BASE + 0x7680..BANK_C2_BASE + 0x7683].copy_from_slice(&[0xA5, 0x1C, 0x60]);

    // Clone Era 0 descriptor for Eras 0..=4 with distinct entry scripts:
    // - Era 0: TM=$17 (default), CGWSEL=$02, CGADSUB=$44, op $35 $7500 -> AlphaHalf + IntervalStep(-1/4, +1/8)
    // - Era 1: TM=$17, CGWSEL=$02, CGADSUB=$04, op $35 $7560 -> Additive5Bit + IntervalStep(-1/4, +1/4)
    // - Era 2: TM=$17, STZ CGWSEL ($00), CGADSUB=$3F, op $35 $7680 (ignored) + op $35 $7600 -> Normal + FixedPoint16_16
    // - Era 3: TM=$13 (BG3 OFF), CGWSEL=$02, CGADSUB=$44 -> NO bg3 emitted
    // - Era 4: TM=$17, hdr[8] = 0x80 skip bit -> NO bg3 emitted
    // - Era 5: TM=$17, hdr[20] = 0x80 skip bit -> NO bg3 emitted
    // - Era 6: TM=$17, BGMODE=$01 (bit 3 clear), CGWSEL=$02, CGADSUB=$44 -> high_priority_over_obj == false
    let scripts: [&[u8]; 7] = [
        &[
            0x00, 0x13, 0x45, 0x00, 0x02, 0x13, 0x46, 0x00, 0x44, 0x35, 0x00, 0x75, 0x38, 32,
        ],
        &[
            0x00, 0x13, 0x45, 0x00, 0x02, 0x13, 0x46, 0x00, 0x04, 0x35, 0x60, 0x75, 0x38, 32,
        ],
        &[
            0x00, 0x10, 0x45, 0x00, 0x13, 0x46, 0x00, 0x3F, 0x35, 0x80, 0x76, 0x35, 0x00, 0x76,
            0x38, 32,
        ],
        &[
            0x00, 0x13, 0x41, 0x00, 0x13, 0x13, 0x42, 0x00, 0x13, 0x13, 0x45, 0x00, 0x02, 0x13,
            0x46, 0x00, 0x44, 0x38, 32,
        ],
        &[
            0x00, 0x13, 0x45, 0x00, 0x02, 0x13, 0x46, 0x00, 0x44, 0x38, 32,
        ],
        &[
            0x00, 0x13, 0x45, 0x00, 0x02, 0x13, 0x46, 0x00, 0x44, 0x38, 32,
        ],
        &[
            0x00, 0x13, 0x1E, 0x00, 0x01, 0x13, 0x45, 0x00, 0x02, 0x13, 0x46, 0x00, 0x44, 0x38, 32,
        ],
    ];

    let base_hdr: [u8; 23] = bytes[0x06_FD10..0x06_FD10 + 23].try_into().unwrap();
    for (era, scr) in scripts.iter().enumerate() {
        let hdr_ptr = 0xFD10u16 + (era as u16) * 0x20;
        let ptr_off = OVERWORLD_ERA_HDRS_OFFSET + era * 2;
        bytes[ptr_off..ptr_off + 2].copy_from_slice(&hdr_ptr.to_le_bytes());

        let mut hdr = base_hdr;
        hdr[8] = if era == 4 { 0x80 } else { 10 };
        hdr[20] = if era == 5 { 0x80 } else { 0 };
        hdr[22] = era as u8;
        let dst = 0x06_0000 + usize::from(hdr_ptr);
        bytes[dst..dst + 23].copy_from_slice(&hdr);

        let scr_lz = wrap_lzss_literals(scr);
        let scr_file = 0x3E_E000 + era * 0x100;
        bytes[scr_file..scr_file + scr_lz.len()].copy_from_slice(&scr_lz);
        write_snes_ptr(
            &mut bytes,
            OVERWORLD_SCRIPTS_OFFSET,
            era,
            0xFE_E000 + (era as u32) * 0x100,
        );
    }

    let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
    let ow = extract_overworld_and_eras(&rom, &mut []).expect("extract overworld");
    assert_eq!(ow.maps.len(), 7);

    // Era 0: AlphaHalf, 2bpp, 64x32 screenblock decoded, IntervalStep(-1/4, +1/8), MapEntryCamera, high_priority_over_obj.
    let bg3_0 = ow.maps[0]
        .layers
        .iter()
        .find(|l| l.name == "bg3")
        .expect("era 0 emits bg3");
    assert_eq!(bg3_0.tileset.as_deref(), Some("ts_ow_00_l3"));
    assert_eq!(bg3_0.tileset_bpp, Some(2));
    assert_eq!(bg3_0.blend, BlendMode::AlphaHalf);
    assert_eq!(bg3_0.tiles.len(), 64 * 32);
    assert_eq!(bg3_0.tiles[2 * 64 + 35].tile, 2);
    assert_eq!(bg3_0.tiles[2 * 64 + 35].palette, 4);
    assert!(bg3_0.tiles[2 * 64 + 35].high_priority);
    assert_eq!(bg3_0.tiles[17 * 64 + 3].tile, 0);
    let spec0 = bg3_0.overlay.as_ref().expect("era 0 overlay spec");
    assert_eq!((spec0.width_tiles, spec0.height_tiles), (64, 32));
    assert!(spec0.wrap);
    assert_eq!(spec0.scroll_origin, LayerScrollOrigin::MapEntryCamera);
    assert!(spec0.reset_on_map_enter);
    assert!(spec0.high_priority_over_obj);
    assert_eq!(
        spec0.drift,
        Some(LayerDriftClock::IntervalStep {
            step_x_px: -1,
            period_x_ticks: 4,
            step_y_px: 1,
            period_y_ticks: 8,
        })
    );

    // Era 1: Additive5Bit + IntervalStep(-1/4, +1/4) from shared single-mask block.
    let bg3_1 = ow.maps[1]
        .layers
        .iter()
        .find(|l| l.name == "bg3")
        .expect("era 1 emits bg3");
    assert_eq!(bg3_1.blend, BlendMode::Additive5Bit);
    assert_eq!(
        bg3_1.overlay.as_ref().expect("era 1 overlay").drift,
        Some(LayerDriftClock::IntervalStep {
            step_x_px: -1,
            period_x_ticks: 4,
            step_y_px: 1,
            period_y_ticks: 4,
        })
    );

    // Era 2: fixed-color CGWSEL=$00 -> Normal + skips non-BG3 task + decodes FixedPoint16_16.
    let bg3_2 = ow.maps[2]
        .layers
        .iter()
        .find(|l| l.name == "bg3")
        .expect("era 2 emits bg3");
    assert_eq!(bg3_2.blend, BlendMode::Normal);
    assert_eq!(
        bg3_2.overlay.as_ref().expect("era 2 overlay").drift,
        Some(LayerDriftClock::FixedPoint16_16 {
            vel_x_subpx: 0xFFFC_8931u32 as i32,
            vel_y_subpx: 0x0002_0000,
        })
    );

    // Era 3: TM=$13 (BG3 bit clear) -> NO bg3 layer and NO ts_ow_03_l3 tileset!
    assert!(
        !ow.maps[3].layers.iter().any(|l| l.name == "bg3"),
        "era 3 with TM=$13 must not emit bg3"
    );
    assert!(!ow.tilesets.iter().any(|t| t.id == "ts_ow_03_l3"));

    // Era 4: hdr[8] = 0x80 skip bit -> NO bg3 layer and NO ts_ow_04_l3 tileset!
    assert!(
        !ow.maps[4].layers.iter().any(|l| l.name == "bg3"),
        "era 4 with hdr[8]=0x80 skip must not emit bg3"
    );
    assert!(!ow.tilesets.iter().any(|t| t.id == "ts_ow_04_l3"));

    // Era 5: hdr[20] = 0x80 skip bit -> NO bg3 layer and NO ts_ow_05_l3 tileset!
    assert!(
        !ow.maps[5].layers.iter().any(|l| l.name == "bg3"),
        "era 5 with hdr[20]=0x80 skip must not emit bg3"
    );
    assert!(!ow.tilesets.iter().any(|t| t.id == "ts_ow_05_l3"));

    // Era 6: BGMODE=$01 (bit 3 clear) -> bg3 emitted with high_priority_over_obj == false.
    let bg3_6 = ow.maps[6]
        .layers
        .iter()
        .find(|l| l.name == "bg3")
        .expect("era 6 emits bg3");
    assert_eq!(bg3_6.blend, BlendMode::AlphaHalf);
    assert!(
        !bg3_6
            .overlay
            .as_ref()
            .expect("era 6 overlay")
            .high_priority_over_obj
    );
}
