use std::collections::BTreeMap;

use pendulum_core::sim::types::SUBPIXELS_PER_PIXEL;
use pendulum_core::{ContentStack, GameDatabase, InputFrame, WorldSim};
use pendulum_importer::HIROM_4MB_SIZE;
use pendulum_schema::{
    ActorSpawn, CharacterDef, CharacterStats, Element, ElementAffinity, FlagDef, MapDef, MapKind,
    MapSpawn, SpawnAnchor,
};

use crate::cpu::CpuError;
use crate::memory_map::{BattleMathMemoryMap, FlagBinding, OracleMemoryMap};
use crate::model_check::{
    BattleMathCase, DEFAULT_BOOT_MAX_STEPS, DEFAULT_FRAME_MAX_STEPS, ModelCheckReport,
    ModelCheckTolerance, SnesOracle, run_battle_math_model_check, run_world_model_check,
};

const HIROM_HEADER_OFFSET: usize = 0xFFC0;
const WORLD_CODE_ORG: u16 = 0x8000;
const WORLD_NMI_ORG: u16 = 0x8400;
const WORLD_X_ADDR: u32 = 0x7E_0200;
const WORLD_Y_ADDR: u32 = 0x7E_0202;
const WORLD_FACING_ADDR: u32 = 0x7E_0204;

const BATTLE_CODE_ORG: u16 = 0x8000;
const BATTLE_NMI_ORG: u16 = 0x8400;
const BATTLE_LAYOUT: BattleMathMemoryMap = BattleMathMemoryMap {
    attacker_power_addr: 0x7E_1000,
    target_defense_addr: 0x7E_1002,
    element_code_addr: 0x7E_1004,
    affinity_code_addr: 0x7E_1005,
    target_protect_addr: 0x7E_1006,
    target_barrier_addr: 0x7E_1007,
    core_protected_addr: 0x7E_1008,
    trigger_flag_addr: 0x7E_1009,
    out_outcome_kind_addr: 0x7E_100A,
    out_amount_addr: 0x7E_100C,
};

/// Clean-room MIT 65C816 assembler for synthesizing deterministic headless oracle test ROMs.
pub(crate) struct Asm65816 {
    org: u16,
    bytes: Vec<u8>,
    labels: BTreeMap<String, u16>,
    rel8_fixups: Vec<(usize, String)>,
    abs16_fixups: Vec<(usize, String)>,
}

impl Asm65816 {
    pub(crate) fn new(org: u16) -> Self {
        Self {
            org,
            bytes: Vec::new(),
            labels: BTreeMap::new(),
            rel8_fixups: Vec::new(),
            abs16_fixups: Vec::new(),
        }
    }

    fn pc(&self) -> u16 {
        self.org.wrapping_add(self.bytes.len() as u16)
    }

    pub(crate) fn label(&mut self, name: &str) {
        self.labels.insert(name.to_string(), self.pc());
    }

    pub(crate) fn op(&mut self, opcode: u8) {
        self.bytes.push(opcode);
    }

    pub(crate) fn op_u8(&mut self, opcode: u8, val: u8) {
        self.bytes.push(opcode);
        self.bytes.push(val);
    }

    pub(crate) fn op_u16(&mut self, opcode: u8, val: u16) {
        self.bytes.push(opcode);
        self.bytes.extend_from_slice(&val.to_le_bytes());
    }

    pub(crate) fn op_u24(&mut self, opcode: u8, addr: u32) {
        self.bytes.push(opcode);
        self.bytes.push(addr as u8);
        self.bytes.push((addr >> 8) as u8);
        self.bytes.push((addr >> 16) as u8);
    }

    pub(crate) fn branch(&mut self, opcode: u8, target_label: &str) {
        self.bytes.push(opcode);
        let patch_at = self.bytes.len();
        self.bytes.push(0);
        self.rel8_fixups.push((patch_at, target_label.to_string()));
    }

    pub(crate) fn jmp_abs_label(&mut self, target_label: &str) {
        self.bytes.push(0x4C);
        let patch_at = self.bytes.len();
        self.bytes.extend_from_slice(&[0, 0]);
        self.abs16_fixups.push((patch_at, target_label.to_string()));
    }

    pub(crate) fn jsr_abs_label(&mut self, target_label: &str) {
        self.bytes.push(0x20);
        let patch_at = self.bytes.len();
        self.bytes.extend_from_slice(&[0, 0]);
        self.abs16_fixups.push((patch_at, target_label.to_string()));
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        for (pos, target) in self.rel8_fixups {
            let target_pc = *self
                .labels
                .get(&target)
                .unwrap_or_else(|| panic!("missing rel8 label {target}"));
            let next_pc = self.org.wrapping_add((pos + 1) as u16);
            let diff = i32::from(target_pc) - i32::from(next_pc);
            let rel =
                i8::try_from(diff).unwrap_or_else(|_| panic!("branch out of range: {target}"));
            self.bytes[pos] = rel as u8;
        }
        for (pos, target) in self.abs16_fixups {
            let target_pc = *self
                .labels
                .get(&target)
                .unwrap_or_else(|| panic!("missing abs16 label {target}"));
            self.bytes[pos..pos + 2].copy_from_slice(&target_pc.to_le_bytes());
        }
        self.bytes
    }
}

pub(crate) fn build_hirom_4mb(
    title: &str,
    segments: &[(u16, &[u8])],
    reset_pc: u16,
    nmi_pc: u16,
) -> Vec<u8> {
    let mut payload = vec![0u8; HIROM_4MB_SIZE];
    for &(org, data) in segments {
        let start = usize::from(org);
        payload[start..start + data.len()].copy_from_slice(data);
    }

    let mut hdr_title = [b' '; 21];
    let raw = title.as_bytes();
    let copy_len = raw.len().min(21);
    hdr_title[..copy_len].copy_from_slice(&raw[..copy_len]);
    payload[HIROM_HEADER_OFFSET..HIROM_HEADER_OFFSET + 21].copy_from_slice(&hdr_title);
    payload[HIROM_HEADER_OFFSET + 21] = 0x31; // Fast HiROM
    payload[0xFFFC..0xFFFE].copy_from_slice(&reset_pc.to_le_bytes());
    payload[0xFFEA..0xFFEC].copy_from_slice(&nmi_pc.to_le_bytes());
    payload[0xFFFA..0xFFFC].copy_from_slice(&nmi_pc.to_le_bytes());

    let sum_without_hdr: u16 = payload
        .iter()
        .enumerate()
        .filter(|(idx, _)| !(HIROM_HEADER_OFFSET + 28..HIROM_HEADER_OFFSET + 32).contains(idx))
        .fold(0u16, |acc, (_, &b)| acc.wrapping_add(u16::from(b)));
    let checksum = sum_without_hdr.wrapping_add(0x01FE);
    let complement = checksum ^ 0xFFFF;
    payload[HIROM_HEADER_OFFSET + 28..HIROM_HEADER_OFFSET + 30]
        .copy_from_slice(&complement.to_le_bytes());
    payload[HIROM_HEADER_OFFSET + 30..HIROM_HEADER_OFFSET + 32]
        .copy_from_slice(&checksum.to_le_bytes());
    payload
}

/// Builds a 100% original MIT checksum-valid 4 MiB synthetic HiROM matching [`build_synthetic_world_sim`].
pub fn build_world_model_test_rom() -> Vec<u8> {
    // World room: 8x6 tiles of 16px, player starts at (2, 2) => x=640, y=640 (subpx).
    // Half hitbox = 85 -> walkable x in [85, 1962], y in [85, 1450].
    // Solid beacon actor at (4, 2) => x=1152, y=640, actor_radius=192 => stops when |x-1152|<192 && |y-640|<192.
    let mut boot = Asm65816::new(WORLD_CODE_ORG);
    boot.op(0x18); // CLC
    boot.op(0xFB); // XCE -> native mode
    boot.op_u8(0xC2, 0x30); // REP #$30 -> 16-bit A/X/Y
    boot.op_u16(0xA9, 640); // initial player_x_subpx
    boot.op_u24(0x8F, WORLD_X_ADDR);
    boot.op_u16(0xA9, 640); // initial player_y_subpx
    boot.op_u24(0x8F, WORLD_Y_ADDR);
    boot.op_u16(0xA9, 1); // facing = Down (0:Up, 1:Down, 2:Left, 3:Right)
    boot.op_u24(0x8F, WORLD_FACING_ADDR);
    boot.op_u8(0xE2, 0x20); // SEP #$20 -> 8-bit A
    boot.op_u8(0xA9, 0x81); // enable NMI + auto-joypad read
    boot.op_u16(0x8D, 0x4200);
    boot.op_u8(0xC2, 0x20); // REP #$20
    boot.label("idle_loop");
    boot.op(0xCB); // WAI
    boot.jmp_abs_label("idle_loop");
    let boot_bytes = boot.finish();

    let mut nmi = Asm65816::new(WORLD_NMI_ORG);
    nmi.op_u8(0xC2, 0x30); // REP #$30 -> 16-bit A/X/Y
    nmi.op_u16(0xAD, 0x4218); // LDA $4218 -> 16-bit joypad1 in A
    nmi.op_u16(0x8D, 0x0100); // save joypad in $0100
    // Check facing & X movement first (matching WorldSim::apply_movement axis order!).
    // DP scratch: $00=dx, $02=dy, $04=cand_x, $06=cand_y
    nmi.op_u8(0x64, 0x00); // STZ $00 (dx)
    nmi.op_u8(0x64, 0x02); // STZ $02 (dy)

    // Left (JOY_LEFT = $0200) -> dx = -24, facing = 2
    nmi.op_u16(0xAD, 0x0100);
    nmi.op_u16(0x89, 0x0200); // BIT #$0200
    nmi.branch(0xF0, "chk_right");
    nmi.op_u16(0xA9, (-24i16) as u16);
    nmi.op_u8(0x85, 0x00);
    nmi.op_u16(0xA9, 2);
    nmi.op_u24(0x8F, WORLD_FACING_ADDR);
    nmi.branch(0x80, "chk_up");

    nmi.label("chk_right");
    nmi.op_u16(0xAD, 0x0100);
    nmi.op_u16(0x89, 0x0100); // BIT #$0100
    nmi.branch(0xF0, "chk_up");
    nmi.op_u16(0xA9, 24);
    nmi.op_u8(0x85, 0x00);
    nmi.op_u16(0xA9, 3);
    nmi.op_u24(0x8F, WORLD_FACING_ADDR);

    nmi.label("chk_up");
    nmi.op_u16(0xAD, 0x0100);
    nmi.op_u16(0x89, 0x0800); // BIT #$0800
    nmi.branch(0xF0, "chk_down");
    nmi.op_u16(0xA9, (-24i16) as u16);
    nmi.op_u8(0x85, 0x02);
    nmi.op_u8(0xA5, 0x00); // only overwrite facing with Up/Down when dx == 0
    nmi.branch(0xD0, "apply_x");
    nmi.op_u16(0xA9, 0);
    nmi.op_u24(0x8F, WORLD_FACING_ADDR);
    nmi.branch(0x80, "apply_x");

    nmi.label("chk_down");
    nmi.op_u16(0xAD, 0x0100);
    nmi.op_u16(0x89, 0x0400); // BIT #$0400
    nmi.branch(0xF0, "apply_x");
    nmi.op_u16(0xA9, 24);
    nmi.op_u8(0x85, 0x02);
    nmi.op_u8(0xA5, 0x00);
    nmi.branch(0xD0, "apply_x");
    nmi.op_u16(0xA9, 1);
    nmi.op_u24(0x8F, WORLD_FACING_ADDR);

    // Apply X movement: cand_x = x + dx
    nmi.label("apply_x");
    nmi.op_u8(0xA5, 0x00);
    nmi.branch(0xF0, "apply_y");
    nmi.op_u24(0xAF, WORLD_X_ADDR);
    nmi.op(0x18);
    nmi.op_u8(0x65, 0x00);
    nmi.op_u8(0x85, 0x04); // cand_x
    // Map bounds check: 85 <= cand_x <= 1962
    nmi.op_u16(0xC9, 85);
    nmi.branch(0x30, "apply_y"); // BMI
    nmi.branch(0x90, "apply_y"); // BCC (< 85)
    nmi.op_u16(0xC9, 1963);
    nmi.branch(0xB0, "apply_y"); // BCS (>= 1963)
    // Beacon blocking check (beacon at (1152, 640), radius 192: block if 961 <= cand_x <= 1343 and 449 <= y <= 831)
    nmi.op_u8(0xA5, 0x04);
    nmi.op_u16(0xC9, 961);
    nmi.branch(0x90, "commit_x");
    nmi.op_u16(0xC9, 1344);
    nmi.branch(0xB0, "commit_x");
    nmi.op_u24(0xAF, WORLD_Y_ADDR);
    nmi.op_u16(0xC9, 449);
    nmi.branch(0x90, "commit_x");
    nmi.op_u16(0xC9, 832);
    nmi.branch(0xB0, "commit_x");
    nmi.branch(0x80, "apply_y");

    nmi.label("commit_x");
    nmi.op_u8(0xA5, 0x04);
    nmi.op_u24(0x8F, WORLD_X_ADDR);

    // Apply Y movement: cand_y = y + dy
    nmi.label("apply_y");
    nmi.op_u8(0xA5, 0x02);
    nmi.branch(0xF0, "chk_confirm");
    nmi.op_u24(0xAF, WORLD_Y_ADDR);
    nmi.op(0x18);
    nmi.op_u8(0x65, 0x02);
    nmi.op_u8(0x85, 0x06); // cand_y
    nmi.op_u16(0xC9, 85);
    nmi.branch(0x90, "chk_confirm");
    nmi.op_u16(0xC9, 1451);
    nmi.branch(0xB0, "chk_confirm");
    // Beacon check with updated x
    nmi.op_u24(0xAF, WORLD_X_ADDR);
    nmi.op_u16(0xC9, 961);
    nmi.branch(0x90, "commit_y");
    nmi.op_u16(0xC9, 1344);
    nmi.branch(0xB0, "commit_y");
    nmi.op_u8(0xA5, 0x06);
    nmi.op_u16(0xC9, 449);
    nmi.branch(0x90, "commit_y");
    nmi.op_u16(0xC9, 832);
    nmi.branch(0xB0, "commit_y");
    nmi.branch(0x80, "chk_confirm");

    nmi.label("commit_y");
    nmi.op_u8(0xA5, 0x06);
    nmi.op_u24(0x8F, WORLD_Y_ADDR);

    // Confirm (JOY_A = $0080) probes one tile (256 subpx) ahead along facing and checks both axes
    // against beacon at (1152, 640) with reach 256 (x in [896, 1408], y in [384, 896]),
    // matching `WorldSim::try_activate_in_front`.
    // DP scratch: $08=probe_x, $0A=probe_y
    nmi.label("chk_confirm");
    nmi.op_u16(0xAD, 0x0100);
    nmi.op_u16(0x89, 0x0080); // BIT #$0080
    nmi.branch(0xD0, "confirm_probe");
    nmi.jmp_abs_label("nmi_done");

    nmi.label("confirm_probe");
    nmi.op_u24(0xAF, WORLD_X_ADDR);
    nmi.op_u8(0x85, 0x08);
    nmi.op_u24(0xAF, WORLD_Y_ADDR);
    nmi.op_u8(0x85, 0x0A);

    nmi.op_u24(0xAF, WORLD_FACING_ADDR);
    nmi.branch(0xD0, "chk_face_down");
    // facing == 0 (Up): probe_y -= 256
    nmi.op_u8(0xA5, 0x0A);
    nmi.op(0x38); // SEC
    nmi.op_u16(0xE9, 256);
    nmi.op_u8(0x85, 0x0A);
    nmi.branch(0x80, "chk_probe_bounds");

    nmi.label("chk_face_down");
    nmi.op_u16(0xC9, 1);
    nmi.branch(0xD0, "chk_face_left");
    // facing == 1 (Down): probe_y += 256
    nmi.op_u8(0xA5, 0x0A);
    nmi.op(0x18); // CLC
    nmi.op_u16(0x69, 256);
    nmi.op_u8(0x85, 0x0A);
    nmi.branch(0x80, "chk_probe_bounds");

    nmi.label("chk_face_left");
    nmi.op_u16(0xC9, 2);
    nmi.branch(0xD0, "chk_face_right");
    // facing == 2 (Left): probe_x -= 256
    nmi.op_u8(0xA5, 0x08);
    nmi.op(0x38); // SEC
    nmi.op_u16(0xE9, 256);
    nmi.op_u8(0x85, 0x08);
    nmi.branch(0x80, "chk_probe_bounds");

    nmi.label("chk_face_right");
    nmi.op_u16(0xC9, 3);
    nmi.branch(0xD0, "nmi_done");
    // facing == 3 (Right): probe_x += 256
    nmi.op_u8(0xA5, 0x08);
    nmi.op(0x18); // CLC
    nmi.op_u16(0x69, 256);
    nmi.op_u8(0x85, 0x08);

    // Beacon (1152, 640), reach 256 => unsigned bounds check rejects any wrapped negative probe.
    nmi.label("chk_probe_bounds");
    nmi.op_u8(0xA5, 0x08);
    nmi.op_u16(0xC9, 896);
    nmi.branch(0x90, "nmi_done");
    nmi.op_u16(0xC9, 1409);
    nmi.branch(0xB0, "nmi_done");
    nmi.op_u8(0xA5, 0x0A);
    nmi.op_u16(0xC9, 384);
    nmi.branch(0x90, "nmi_done");
    nmi.op_u16(0xC9, 897);
    nmi.branch(0xB0, "nmi_done");
    // Set story flag $7F0010 bit 0 (rom_7f0010_b0).
    nmi.op_u8(0xE2, 0x20); // SEP #$20
    nmi.op_u24(0xAF, 0x7F_0010);
    nmi.op_u8(0x09, 0x01); // ORA #$01
    nmi.op_u24(0x8F, 0x7F_0010);
    nmi.op_u8(0xC2, 0x20); // REP #$20

    nmi.label("nmi_done");
    nmi.op_u8(0xE2, 0x20); // SEP #$20
    nmi.op_u16(0xAD, 0x4210); // acknowledge RDNMI
    nmi.op(0x40); // RTI
    let nmi_bytes = nmi.finish();

    build_hirom_4mb(
        "PENDULUM MODEL WLD",
        &[(WORLD_CODE_ORG, &boot_bytes), (WORLD_NMI_ORG, &nmi_bytes)],
        WORLD_CODE_ORG,
        WORLD_NMI_ORG,
    )
}

/// Builds a 100% original MIT checksum-valid 4 MiB HiROM computing Pendulum battle damage formulas.
pub fn build_battle_math_test_rom() -> Vec<u8> {
    let mut boot = Asm65816::new(BATTLE_CODE_ORG);
    boot.op(0x18); // CLC
    boot.op(0xFB); // XCE -> native
    boot.op_u8(0xE2, 0x20); // SEP #$20
    boot.op_u8(0xA9, 0x80); // enable NMI
    boot.op_u16(0x8D, 0x4200);
    boot.op_u8(0xC2, 0x30); // REP #$30
    boot.label("loop");
    boot.op(0xCB); // WAI
    boot.jmp_abs_label("loop");
    let boot_bytes = boot.finish();

    let mut nmi = Asm65816::new(BATTLE_NMI_ORG);
    nmi.op_u8(0xE2, 0x20); // SEP #$20
    nmi.op_u24(0xAF, BATTLE_LAYOUT.trigger_flag_addr);
    nmi.branch(0xD0, "run_math");
    nmi.jmp_abs_label("nmi_end");
    nmi.label("run_math");

    // Clear trigger flag and compute SNES 256-scale physical raw damage into DP ($10=lo, $12=hi):
    // `raw = (((power as u32 * 3) * (256 - min(defense, 255))) >> 8).max(1)`.
    nmi.op_u8(0xA9, 0);
    nmi.op_u24(0x8F, BATTLE_LAYOUT.trigger_flag_addr);

    // Step 1: Compute 24-bit `base = power * 3` into DP ($1A=b0, $1B=b1, $1C=b2, $1D=0).
    nmi.op_u24(0xAF, BATTLE_LAYOUT.attacker_power_addr);
    nmi.op_u16(0x8D, 0x4202);
    nmi.op_u8(0xA9, 3);
    nmi.op_u16(0x8D, 0x4203);
    nmi.op_u8(0xC2, 0x20); // 16-bit A
    nmi.op_u16(0xAD, 0x4216);
    nmi.op_u8(0x85, 0x1A); // DP $1A/$1B = lo * 3

    nmi.op_u8(0xE2, 0x20); // 8-bit A
    nmi.op_u24(0xAF, BATTLE_LAYOUT.attacker_power_addr + 1);
    nmi.op_u16(0x8D, 0x4202);
    nmi.op_u8(0xA9, 3);
    nmi.op_u16(0x8D, 0x4203);
    nmi.op_u8(0xC2, 0x20); // 16-bit A
    nmi.op_u16(0xAD, 0x4216);
    nmi.op(0xEB); // XBA -> hi byte in bits 0..7, lo byte in bits 8..15
    nmi.op_u8(0x85, 0x1C);
    nmi.op_u16(0x29, 0xFF00);
    nmi.op(0x18); // CLC
    nmi.op_u8(0x65, 0x1A);
    nmi.op_u8(0x85, 0x1A); // DP $1A/$1B = base_lo16
    nmi.op_u8(0xA5, 0x1C);
    nmi.op_u16(0x29, 0x00FF);
    nmi.op_u16(0x69, 0x0000);
    nmi.op_u8(0x85, 0x1C); // DP $1C/$1D = base_hi16 (b2 in $1C, 0 in $1D)

    // Step 2: Clamp 16-bit target_defense to 255 and apply `(base * (256 - min(def, 255))) >> 8`.
    nmi.op_u24(0xAF, BATTLE_LAYOUT.target_defense_addr);
    nmi.branch(0xD0, "def_nonzero");

    // def == 0 => mitigation == 256 => raw = base
    nmi.op_u8(0xA5, 0x1A);
    nmi.op_u8(0x85, 0x10);
    nmi.op_u8(0xA5, 0x1C);
    nmi.op_u8(0x85, 0x12);
    nmi.jmp_abs_label("check_raw_nonzero");

    nmi.label("def_nonzero");
    nmi.op_u16(0xC9, 0x00FF); // CMP #255
    nmi.branch(0x90, "def_in_range"); // BCC (< 255)
    nmi.op_u16(0xA9, 0x00FF);
    nmi.label("def_in_range");
    // DP $18 (8-bit) = 256 - min(def, 255) in 1..=255.
    nmi.op_u8(0x85, 0x18);
    nmi.op_u16(0xA9, 0x0100);
    nmi.op(0x38); // SEC
    nmi.op_u8(0xE5, 0x18);
    nmi.op_u8(0xE2, 0x20); // 8-bit A
    nmi.op_u8(0x85, 0x18);

    // (base * mit) >> 8 = ((b0 * mit) >> 8) + (b1 * mit) + ((b2 * mit) << 8)
    // Term 0: (b0 * mit) >> 8 -> 16-bit $10/$11, $12/$13 = 0
    nmi.op_u8(0xA5, 0x1A); // b0
    nmi.op_u16(0x8D, 0x4202);
    nmi.op_u8(0xA5, 0x18); // mit
    nmi.op_u16(0x8D, 0x4203);
    nmi.op_u8(0xC2, 0x20); // 16-bit A
    nmi.op_u16(0xAD, 0x4217); // high byte of b0*mit
    nmi.op_u16(0x29, 0x00FF);
    nmi.op_u8(0x85, 0x10);
    nmi.op_u8(0x64, 0x12);

    // Term 1: + (b1 * mit)
    nmi.op_u8(0xE2, 0x20); // 8-bit A
    nmi.op_u8(0xA5, 0x1B); // b1
    nmi.op_u16(0x8D, 0x4202);
    nmi.op_u8(0xA5, 0x18);
    nmi.op_u16(0x8D, 0x4203);
    nmi.op_u8(0xC2, 0x20); // 16-bit A
    nmi.op_u16(0xAD, 0x4216); // LDA $4216
    nmi.op(0x18); // CLC
    nmi.op_u8(0x65, 0x10);
    nmi.op_u8(0x85, 0x10);
    nmi.op_u8(0xA5, 0x12);
    nmi.op_u16(0x69, 0x0000);
    nmi.op_u8(0x85, 0x12);

    // Term 2: + ((b2 * mit) << 8)
    nmi.op_u8(0xE2, 0x20); // 8-bit A
    nmi.op_u8(0xA5, 0x1C); // b2
    nmi.op_u16(0x8D, 0x4202);
    nmi.op_u8(0xA5, 0x18);
    nmi.op_u16(0x8D, 0x4203);
    nmi.op_u8(0xC2, 0x20); // 16-bit A
    nmi.op_u16(0xAD, 0x4216); // b2 * mit
    nmi.op(0xEB); // XBA -> hi byte in bits 0..7, lo byte in bits 8..15
    nmi.op_u8(0x85, 0x1E);
    nmi.op_u16(0x29, 0xFF00);
    nmi.op(0x18); // CLC
    nmi.op_u8(0x65, 0x10);
    nmi.op_u8(0x85, 0x10);
    nmi.op_u8(0xA5, 0x1E);
    nmi.op_u16(0x29, 0x00FF);
    nmi.op_u8(0x65, 0x12); // ADC $12 (includes carry from low word!)
    nmi.op_u8(0x85, 0x12);

    nmi.label("check_raw_nonzero");
    nmi.op_u8(0xA5, 0x10);
    nmi.op_u8(0x05, 0x12);
    nmi.branch(0xD0, "have_raw");

    nmi.label("clamp_raw_one");
    nmi.op_u16(0xA9, 1);
    nmi.op_u8(0x85, 0x10);
    nmi.op_u8(0x64, 0x12); // STZ $12

    nmi.label("have_raw");

    // Switch to 8-bit check on affinity code ($7E1005):
    // 0=Normal, 1=Weak, 2=Resist, 3=Immune, 4=Absorb
    nmi.op_u8(0xE2, 0x20);
    nmi.op_u24(0xAF, BATTLE_LAYOUT.affinity_code_addr);
    nmi.op_u8(0xC9, 3);
    nmi.branch(0xF0, "is_immune");
    nmi.op_u8(0xC9, 4);
    nmi.branch(0xF0, "is_absorb");
    nmi.op_u8(0xC9, 1);
    nmi.branch(0xF0, "is_weak");
    nmi.op_u8(0xC9, 2);
    nmi.branch(0xF0, "is_resist");

    // Normal: dmg = raw (32-bit $14/$16)
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u8(0xA5, 0x10);
    nmi.op_u8(0x85, 0x14);
    nmi.op_u8(0xA5, 0x12);
    nmi.op_u8(0x85, 0x16);
    nmi.branch(0x80, "chk_protect");

    nmi.label("is_immune");
    nmi.op_u8(0xA9, 1);
    nmi.op_u24(0x8F, BATTLE_LAYOUT.out_outcome_kind_addr);
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u16(0xA9, 0);
    nmi.op_u24(0x8F, BATTLE_LAYOUT.out_amount_addr);
    nmi.op_u24(0x8F, BATTLE_LAYOUT.out_amount_addr + 2);
    nmi.jmp_abs_label("nmi_end_16");

    nmi.label("is_absorb");
    nmi.op_u8(0xA9, 2);
    nmi.op_u24(0x8F, BATTLE_LAYOUT.out_outcome_kind_addr);
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u8(0xA5, 0x10);
    nmi.op_u24(0x8F, BATTLE_LAYOUT.out_amount_addr);
    nmi.op_u8(0xA5, 0x12);
    nmi.op_u24(0x8F, BATTLE_LAYOUT.out_amount_addr + 2);
    nmi.jmp_abs_label("nmi_end_16");

    nmi.label("is_weak");
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u8(0xA5, 0x10);
    nmi.op(0x0A); // ASL A
    nmi.op_u8(0x85, 0x14);
    nmi.op_u8(0xA5, 0x12);
    nmi.op(0x2A); // ROL A
    nmi.op_u8(0x85, 0x16);
    nmi.branch(0x80, "chk_protect");

    nmi.label("is_resist");
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u8(0xA5, 0x10);
    nmi.op_u8(0x85, 0x14);
    nmi.op_u8(0xA5, 0x12);
    nmi.op_u8(0x85, 0x16);
    nmi.jsr_abs_label("halve_dmg_32");

    // Protect: only when element_code == 0 and protect == 1
    nmi.label("chk_protect");
    nmi.op_u8(0xE2, 0x20);
    nmi.op_u24(0xAF, BATTLE_LAYOUT.element_code_addr);
    nmi.branch(0xD0, "chk_barrier"); // non-zero => not physical
    nmi.op_u24(0xAF, BATTLE_LAYOUT.target_protect_addr);
    nmi.branch(0xF0, "chk_core");
    nmi.op_u8(0xC2, 0x20);
    nmi.jsr_abs_label("halve_dmg_32");
    nmi.branch(0x80, "chk_core");

    // Barrier: when element_code != 0 and barrier == 1
    nmi.label("chk_barrier");
    nmi.op_u24(0xAF, BATTLE_LAYOUT.target_barrier_addr);
    nmi.branch(0xF0, "chk_core");
    nmi.op_u8(0xC2, 0x20);
    nmi.jsr_abs_label("halve_dmg_32");

    // Core protection: when core_protected == 1
    nmi.label("chk_core");
    nmi.op_u8(0xE2, 0x20);
    nmi.op_u24(0xAF, BATTLE_LAYOUT.core_protected_addr);
    nmi.branch(0xF0, "emit_dmg");
    nmi.op_u8(0xC2, 0x20);
    nmi.jsr_abs_label("halve_dmg_32");

    nmi.label("emit_dmg");
    nmi.op_u8(0xE2, 0x20);
    nmi.op_u8(0xA9, 0);
    nmi.op_u24(0x8F, BATTLE_LAYOUT.out_outcome_kind_addr);
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u8(0xA5, 0x14);
    nmi.op_u24(0x8F, BATTLE_LAYOUT.out_amount_addr);
    nmi.op_u8(0xA5, 0x16);
    nmi.op_u24(0x8F, BATTLE_LAYOUT.out_amount_addr + 2);

    nmi.label("nmi_end_16");
    nmi.op_u8(0xE2, 0x20);
    nmi.label("nmi_end");
    nmi.op_u16(0xAD, 0x4210);
    nmi.op(0x40);

    // Subroutine: 32-bit ($16:$14) = (($16:$14) >> 1).max(1) in 16-bit A mode.
    nmi.label("halve_dmg_32");
    nmi.op_u8(0x46, 0x16); // LSR $16
    nmi.op_u8(0x66, 0x14); // ROR $14
    nmi.op_u8(0xA5, 0x14);
    nmi.op_u8(0x05, 0x16); // ORA $16
    nmi.branch(0xD0, "halve_done");
    nmi.op_u16(0xA9, 1);
    nmi.op_u8(0x85, 0x14);
    nmi.label("halve_done");
    nmi.op(0x60); // RTS
    let nmi_bytes = nmi.finish();

    build_hirom_4mb(
        "PENDULUM MODEL BTL",
        &[(BATTLE_CODE_ORG, &boot_bytes), (BATTLE_NMI_ORG, &nmi_bytes)],
        BATTLE_CODE_ORG,
        BATTLE_NMI_ORG,
    )
}

/// Builds the matching clean-room `GameDatabase` for [`build_world_model_test_rom`].
pub fn build_synthetic_world_sim() -> (WorldSim, OracleMemoryMap) {
    let pack = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("packs/sandbox");
    let mut db: GameDatabase = ContentStack::mount([&pack])
        .expect("mount sandbox")
        .load_database()
        .expect("load sandbox");

    let mut characters = BTreeMap::new();
    characters.insert(
        "pc_0".to_string(),
        CharacterDef {
            name: "Traveler".to_string(),
            sprite: "pc_0".to_string(),
            portrait: None,
            level: 1,
            base_stats: CharacterStats {
                hp: 100,
                mp: 10,
                power: 12,
                speed: 10,
                magic: 8,
                defense: 8,
                magic_defense: 8,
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

    let mut flags = BTreeMap::new();
    flags.insert(
        "beacon_triggered".to_string(),
        FlagDef {
            description: "Synthetic model beacon triggered.".to_string(),
            default_value: false,
            legacy_address: None,
        },
    );

    let mut maps = BTreeMap::new();
    maps.insert(
        "model_room".to_string(),
        MapDef {
            id: "model_room".to_string(),
            name: "Model Room".to_string(),
            width: 8,
            height: 6,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: Some("model_room".to_string()),
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 8 * 6],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 2,
                tile_y: 2,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: vec![ActorSpawn {
                id: "beacon".to_string(),
                name: "Beacon".to_string(),
                sprite: "npc_001".to_string(),
                tile_x: 4,
                tile_y: 2,
                solid: true,
                tint: [255, 200, 90, 255],
            }],
        },
    );

    let mut scripts = BTreeMap::new();
    scripts.insert(
        "model_room".to_string(),
        pendulum_core::ScriptProgram::parse(
            r#"
            handler activate("beacon") {
                set_flag("beacon_triggered", true)
            }
            "#,
        )
        .expect("parse model script"),
    );

    db.entry_map = "model_room".to_string();
    db.entry_spawn = Some("default".to_string());
    db.characters = characters;
    db.flags = flags;
    db.maps = maps;
    db.scripts = scripts;

    let sim = WorldSim::new(db).expect("boot synthetic world sim");
    let mem_map = OracleMemoryMap {
        player_x_addr: WORLD_X_ADDR,
        player_y_addr: WORLD_Y_ADDR,
        coord_subpx_scale: SUBPIXELS_PER_PIXEL,
        flags: vec![
            FlagBinding::from_rom_flag("beacon_triggered", "rom_7f0010_b0")
                .expect("valid rom flag name"),
        ],
    };
    (sim, mem_map)
}

pub fn default_world_model_inputs() -> Vec<InputFrame> {
    let mut frames = Vec::new();
    // Walk UP to north wall boundary, then back SOUTH to y=2 (tile center 40px), then WEST into wall,
    // then EAST into the solid Beacon actor at (4, 2), and press Confirm to trigger rom_7f0010_b0.
    for _ in 0..30 {
        frames.push(InputFrame {
            move_y: -1,
            ..InputFrame::default()
        });
    }
    for _ in 0..24 {
        frames.push(InputFrame {
            move_y: 1,
            ..InputFrame::default()
        });
    }
    for _ in 0..25 {
        frames.push(InputFrame {
            move_x: -1,
            ..InputFrame::default()
        });
    }
    for _ in 0..40 {
        frames.push(InputFrame {
            move_x: 1,
            ..InputFrame::default()
        });
    }
    frames.push(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    });
    frames
}

pub fn default_battle_math_cases() -> Vec<BattleMathCase> {
    vec![
        BattleMathCase {
            label: "physical_normal".to_string(),
            attacker_power: 18,
            target_defense: 12,
            element: Element::Physical,
            affinity: ElementAffinity::Normal,
            protect: false,
            barrier: false,
            core_protected: false,
        },
        BattleMathCase {
            label: "physical_weak_high_power".to_string(),
            attacker_power: 140,
            target_defense: 25,
            element: Element::Physical,
            affinity: ElementAffinity::Weak,
            protect: false,
            barrier: false,
            core_protected: false,
        },
        BattleMathCase {
            label: "physical_protect_and_core".to_string(),
            attacker_power: 22,
            target_defense: 8,
            element: Element::Physical,
            affinity: ElementAffinity::Normal,
            protect: true,
            barrier: false,
            core_protected: true,
        },
        BattleMathCase {
            label: "lightning_weak_barrier".to_string(),
            attacker_power: 15,
            target_defense: 9,
            element: Element::Lightning,
            affinity: ElementAffinity::Weak,
            protect: false,
            barrier: true,
            core_protected: false,
        },
        BattleMathCase {
            label: "water_resist_barrier_core".to_string(),
            attacker_power: 12,
            target_defense: 10,
            element: Element::Water,
            affinity: ElementAffinity::Resist,
            protect: false,
            barrier: true,
            core_protected: true,
        },
        BattleMathCase {
            label: "fire_immune".to_string(),
            attacker_power: 25,
            target_defense: 10,
            element: Element::Fire,
            affinity: ElementAffinity::Immune,
            protect: true,
            barrier: true,
            core_protected: true,
        },
        BattleMathCase {
            label: "shadow_absorb".to_string(),
            attacker_power: 20,
            target_defense: 7,
            element: Element::Shadow,
            affinity: ElementAffinity::Absorb,
            protect: false,
            barrier: false,
            core_protected: false,
        },
        BattleMathCase {
            label: "low_power_clamped_to_one".to_string(),
            attacker_power: 1,
            target_defense: 250,
            element: Element::Physical,
            affinity: ElementAffinity::Resist,
            protect: true,
            barrier: false,
            core_protected: false,
        },
        BattleMathCase {
            label: "core_protected_floor".to_string(),
            attacker_power: 2,
            target_defense: 50,
            element: Element::Physical,
            affinity: ElementAffinity::Resist,
            protect: true,
            barrier: false,
            core_protected: true,
        },
    ]
}

pub const fn battle_math_memory_map() -> BattleMathMemoryMap {
    BATTLE_LAYOUT
}

/// Runs both built-in clean-room synthetic 65C816 model-check suites (world traversal/flags + battle math).
pub fn run_builtin_self_test() -> Result<(ModelCheckReport, ModelCheckReport), CpuError> {
    let world_rom = pendulum_importer::RomImage::from_bytes(build_world_model_test_rom())
        .expect("synthetic world test ROM valid");
    assert!(world_rom.info().checksum_valid);
    let mut world_oracle = SnesOracle::from_rom(&world_rom);
    world_oracle.boot(DEFAULT_BOOT_MAX_STEPS)?;
    let (mut world_sim, mem_map) = build_synthetic_world_sim();
    let world_report = run_world_model_check(
        &mut world_oracle,
        &mut world_sim,
        &mem_map,
        &default_world_model_inputs(),
        ModelCheckTolerance::default(),
        DEFAULT_FRAME_MAX_STEPS,
    )?;

    let battle_rom = pendulum_importer::RomImage::from_bytes(build_battle_math_test_rom())
        .expect("synthetic battle test ROM valid");
    assert!(battle_rom.info().checksum_valid);
    let mut battle_oracle = SnesOracle::from_rom(&battle_rom);
    battle_oracle.boot(DEFAULT_BOOT_MAX_STEPS)?;
    let battle_report = run_battle_math_model_check(
        &mut battle_oracle,
        &default_battle_math_cases(),
        &battle_math_memory_map(),
        ModelCheckTolerance::default(),
        DEFAULT_FRAME_MAX_STEPS,
    )?;

    Ok((world_report, battle_report))
}
