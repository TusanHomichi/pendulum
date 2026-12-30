use std::collections::BTreeMap;

use pendulum_core::{
    BattleCombatant, CombatantSide, ElementalOutcome, InputFrame, WorldSim,
    physical_attack_raw_damage, resolve_elemental_damage,
};
use pendulum_importer::RomImage;
use pendulum_schema::{Element, ElementAffinity, MultipartRole, StatusEffect};

use crate::bus::SnesBus;
use crate::cpu::{Cpu65816, CpuError};
use crate::memory_map::{BattleMathMemoryMap, OracleMemoryMap, input_frame_to_snes_joypad};

pub const DEFAULT_BOOT_MAX_STEPS: usize = 50_000;
pub const DEFAULT_FRAME_MAX_STEPS: usize = 50_000;
/// Total SNES master clocks per 60Hz NTSC frame (262 scanlines * 1,364 master clocks).
pub const NTSC_FRAME_MASTER_CLOCKS: u64 = 262 * 1_364;
/// SNES master clocks spent inside the 37-scanline NTSC vertical blank window.
const NTSC_VBLANK_MASTER_CLOCKS: u64 = 37 * 1_364;

/// Acceptable numeric tolerance when comparing synthetic 65C816 model RAM against `pendulum-core`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelCheckTolerance {
    pub position_px: i32,
    pub damage_hp: u32,
}

/// Recorded divergence between the synthetic 65C816 model and `pendulum-core`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelCheckMismatch {
    StoryFlag {
        frame: usize,
        core_flag: String,
        snes_addr: u32,
        bit: u8,
        oracle: bool,
        core: bool,
    },
    PlayerPosition {
        frame: usize,
        oracle_px: (i32, i32),
        core_px: (i32, i32),
    },
    BattleOutcome {
        case_label: String,
        oracle_kind: u8,
        core_kind: u8,
    },
    BattleDamage {
        case_label: String,
        oracle_amount: u32,
        core_amount: u32,
    },
}

/// Summary of a headless synthetic 65C816 model check across field frames or combat math cases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCheckReport {
    pub frames_checked: usize,
    pub checks_passed: usize,
    pub mismatches: Vec<ModelCheckMismatch>,
}

impl ModelCheckReport {
    pub fn is_clean(&self) -> bool {
        self.mismatches.is_empty()
    }

    pub fn format_summary(&self) -> String {
        if self.is_clean() {
            format!(
                "PASS ({} frame(s)/case(s), {} check(s), 0 mismatch(es))",
                self.frames_checked, self.checks_passed
            )
        } else {
            format!(
                "FAIL ({} frame(s)/case(s), {} check(s) passed, {} mismatch(es)): {:?}",
                self.frames_checked,
                self.checks_passed,
                self.mismatches.len(),
                self.mismatches
            )
        }
    }
}

/// Headless clean-room SNES HiROM + WDC 65C816 execution model.
#[derive(Debug, Clone)]
pub struct SnesOracle {
    cpu: Cpu65816,
    bus: SnesBus,
}

impl SnesOracle {
    pub fn from_rom(rom: &RomImage) -> Self {
        Self::from_hirom_bytes(rom.bytes().to_vec())
    }

    pub fn from_hirom_bytes(bytes: Vec<u8>) -> Self {
        let mut bus = SnesBus::new(bytes);
        let mut cpu = Cpu65816::default();
        cpu.reset(&mut bus);
        Self { cpu, bus }
    }

    pub fn cpu(&self) -> &Cpu65816 {
        &self.cpu
    }

    pub fn bus(&self) -> &SnesBus {
        &self.bus
    }

    pub fn bus_mut(&mut self) -> &mut SnesBus {
        &mut self.bus
    }

    /// Runs initial reset sequence until the ROM enters its first `WAI` loop or reaches `max_instructions`.
    pub fn boot(&mut self, max_instructions: usize) -> Result<usize, CpuError> {
        let mut executed = 0usize;
        for _ in 0..max_instructions {
            if self.cpu.waiting_for_irq || self.cpu.stopped {
                break;
            }
            self.cpu.step(&mut self.bus)?;
            executed += 1;
        }
        Ok(executed)
    }

    /// Executes one 60Hz VBlank frame (until `WAI`/`STP` or `NTSC_FRAME_MASTER_CLOCKS`) with
    /// `joypad1` latched in `$4218/$4219`, returning elapsed SNES master clocks.
    ///
    /// When the CPU enters `WAI`/`STP` before the end of the frame, `master_clocks` advances across
    /// the idle remainder to `NTSC_FRAME_MASTER_CLOCKS` while `cycles` continues to count executed
    /// CPU cycles only.
    pub fn step_frame(&mut self, joypad1: u16, max_instructions: usize) -> Result<u64, CpuError> {
        let start_clocks = self.cpu.master_clocks;
        self.bus.joypad1 = joypad1;
        self.bus.set_vblank(true);
        if self.bus.nmi_enabled() {
            self.cpu.trigger_nmi(&mut self.bus);
        }
        let mut executed = 0usize;
        while !self.cpu.waiting_for_irq && !self.cpu.stopped {
            let elapsed = self.cpu.master_clocks.saturating_sub(start_clocks);
            if elapsed >= NTSC_VBLANK_MASTER_CLOCKS {
                self.bus.set_vblank(false);
            }
            if elapsed >= NTSC_FRAME_MASTER_CLOCKS {
                break;
            }
            if executed >= max_instructions {
                self.bus.set_vblank(false);
                return Err(CpuError::InstructionLimitExceeded {
                    limit: max_instructions,
                    pbr: self.cpu.pbr,
                    pc: self.cpu.pc,
                });
            }
            self.cpu.step(&mut self.bus)?;
            executed += 1;
        }
        self.bus.set_vblank(false);
        let frame_end = start_clocks.saturating_add(NTSC_FRAME_MASTER_CLOCKS);
        if (self.cpu.waiting_for_irq || self.cpu.stopped) && self.cpu.master_clocks < frame_end {
            self.cpu.master_clocks = frame_end;
        }
        Ok(self.cpu.master_clocks.saturating_sub(start_clocks))
    }
}

/// Steps the synthetic 65C816 model `oracle` and `sim` in 60Hz lockstep and checks player position and bound story flags.
pub fn run_world_model_check(
    oracle: &mut SnesOracle,
    sim: &mut WorldSim,
    mem_map: &OracleMemoryMap,
    inputs: &[InputFrame],
    tolerance: ModelCheckTolerance,
    max_instructions_per_frame: usize,
) -> Result<ModelCheckReport, CpuError> {
    let mut report = ModelCheckReport {
        frames_checked: 0,
        checks_passed: 0,
        mismatches: Vec::new(),
    };
    let scale = mem_map.coord_subpx_scale.max(1) as f32;

    for (frame, &input) in inputs.iter().enumerate() {
        let joy = input_frame_to_snes_joypad(input);
        oracle.step_frame(joy, max_instructions_per_frame)?;
        sim.tick(input);

        let ox_raw = oracle.bus().peek_u16(mem_map.player_x_addr);
        let oy_raw = oracle.bus().peek_u16(mem_map.player_y_addr);
        let oracle_px = (
            (f32::from(ox_raw) / scale).round() as i32,
            (f32::from(oy_raw) / scale).round() as i32,
        );
        let (cx, cy) = sim.player_pos_px();
        let core_px = (cx.round() as i32, cy.round() as i32);

        if (oracle_px.0 - core_px.0).abs() <= tolerance.position_px
            && (oracle_px.1 - core_px.1).abs() <= tolerance.position_px
        {
            report.checks_passed += 1;
        } else {
            report.mismatches.push(ModelCheckMismatch::PlayerPosition {
                frame,
                oracle_px,
                core_px,
            });
        }

        for flag in &mem_map.flags {
            let o_val = oracle.bus().read_flag_at(flag.snes_addr, flag.bit);
            let c_val = sim.flag(&flag.core_flag);
            if o_val == c_val {
                report.checks_passed += 1;
            } else {
                report.mismatches.push(ModelCheckMismatch::StoryFlag {
                    frame,
                    core_flag: flag.core_flag.clone(),
                    snes_addr: flag.snes_addr,
                    bit: flag.bit,
                    oracle: o_val,
                    core: c_val,
                });
            }
        }

        report.frames_checked += 1;
    }

    Ok(report)
}

/// Deterministic combat-math scenario evaluated against both the synthetic 65C816 model and `pendulum-core`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BattleMathCase {
    pub label: String,
    pub attacker_power: u16,
    pub target_defense: u16,
    pub element: Element,
    pub affinity: ElementAffinity,
    pub protect: bool,
    pub barrier: bool,
    pub core_protected: bool,
}

/// Evaluates `cases` through both `oracle`'s synthetic 65C816 combat routine and `pendulum-core` formulas.
pub fn run_battle_math_model_check(
    oracle: &mut SnesOracle,
    cases: &[BattleMathCase],
    layout: &BattleMathMemoryMap,
    tolerance: ModelCheckTolerance,
    max_instructions_per_frame: usize,
) -> Result<ModelCheckReport, CpuError> {
    let mut report = ModelCheckReport {
        frames_checked: 0,
        checks_passed: 0,
        mismatches: Vec::new(),
    };

    for case in cases {
        oracle
            .bus_mut()
            .write_u16(layout.attacker_power_addr, case.attacker_power);
        oracle
            .bus_mut()
            .write_u16(layout.target_defense_addr, case.target_defense);
        oracle
            .bus_mut()
            .write_u8(layout.element_code_addr, element_to_code(case.element));
        oracle
            .bus_mut()
            .write_u8(layout.affinity_code_addr, affinity_to_code(case.affinity));
        oracle
            .bus_mut()
            .write_u8(layout.target_protect_addr, u8::from(case.protect));
        oracle
            .bus_mut()
            .write_u8(layout.target_barrier_addr, u8::from(case.barrier));
        oracle
            .bus_mut()
            .write_u8(layout.core_protected_addr, u8::from(case.core_protected));
        oracle.bus_mut().write_u8(layout.trigger_flag_addr, 1);

        oracle.step_frame(0, max_instructions_per_frame)?;

        let oracle_kind = oracle.bus().peek_u8(layout.out_outcome_kind_addr);
        let oracle_lo = u32::from(oracle.bus().peek_u16(layout.out_amount_addr));
        let oracle_hi = u32::from(oracle.bus().peek_u16(layout.out_amount_addr + 2));
        let oracle_amount = oracle_lo | (oracle_hi << 16);

        let (core_kind, core_amount) = evaluate_core_battle_math(case);
        if oracle_kind != core_kind {
            report.mismatches.push(ModelCheckMismatch::BattleOutcome {
                case_label: case.label.clone(),
                oracle_kind,
                core_kind,
            });
        } else if oracle_amount.abs_diff(core_amount) <= tolerance.damage_hp {
            report.checks_passed += 1;
        } else {
            report.mismatches.push(ModelCheckMismatch::BattleDamage {
                case_label: case.label.clone(),
                oracle_amount,
                core_amount,
            });
        }

        report.frames_checked += 1;
    }

    Ok(report)
}

pub(crate) fn element_to_code(element: Element) -> u8 {
    match element {
        Element::Physical => 0,
        Element::Lightning => 1,
        Element::Water => 2,
        Element::Fire => 3,
        Element::Shadow => 4,
    }
}

pub(crate) fn affinity_to_code(affinity: ElementAffinity) -> u8 {
    match affinity {
        ElementAffinity::Normal => 0,
        ElementAffinity::Weak => 1,
        ElementAffinity::Resist => 2,
        ElementAffinity::Immune => 3,
        ElementAffinity::Absorb => 4,
    }
}

fn evaluate_core_battle_math(case: &BattleMathCase) -> (u8, u32) {
    let mut affinities = BTreeMap::new();
    affinities.insert(case.element, case.affinity);
    let mut statuses = BTreeMap::new();
    if case.protect {
        statuses.insert(StatusEffect::Protect, u16::MAX);
    }
    if case.barrier {
        statuses.insert(StatusEffect::Barrier, u16::MAX);
    }
    let dummy_target = BattleCombatant {
        id: "dummy".to_string(),
        def_id: "dummy".to_string(),
        name: "Dummy".to_string(),
        sprite: "dummy".to_string(),
        side: CombatantSide::Enemy,
        level: 1,
        hp: 500,
        max_hp: 500,
        mp: 0,
        max_mp: 0,
        power: 1,
        speed: 1,
        magic: 1,
        defense: case.target_defense,
        magic_defense: case.target_defense,
        stamina: 0,
        hit: 0,
        evade: 0,
        crit_rate: 0,
        exp: 0,
        atb: 0,
        tech_points: 0,
        x_subpx: 0,
        y_subpx: 0,
        prev_x_subpx: 0,
        prev_y_subpx: 0,
        home_x_subpx: 0,
        home_y_subpx: 0,
        start_x_subpx: 0,
        start_y_subpx: 0,
        tint: [255; 4],
        techs: Vec::new(),
        exp_reward: 0,
        gold_reward: 0,
        tp_reward: 0,
        drop_item: None,
        charm_item: None,
        statuses,
        poison_tick_accum: 0,
        elemental_affinities: affinities,
        status_immunities: Vec::new(),
        ai_script: None,
        multipart_group: None,
        multipart_role: MultipartRole::Standard,
        protected_while_parts_alive: case.core_protected,
        phase_index: 0,
        ai_turns_taken: 0,
        times_hit: 0,
        ai_counter: 0,
        last_attacker_party_idx: None,
        rule_cooldowns: BTreeMap::new(),
        counter_cooldowns: BTreeMap::new(),
        ai_cycle_cursors: BTreeMap::new(),
        field_slot: None,
    };
    let raw = physical_attack_raw_damage(case.attacker_power, case.target_defense);
    match resolve_elemental_damage(raw, case.element, &dummy_target, case.core_protected) {
        ElementalOutcome::Damage(amount) => (0, amount),
        ElementalOutcome::Immune => (1, 0),
        ElementalOutcome::Absorb(amount) => (2, amount),
    }
}
