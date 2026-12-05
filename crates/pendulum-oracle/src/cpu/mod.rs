mod ops;

use thiserror::Error;

use crate::bus::SnesBus;

pub(super) const FLAG_C: u8 = 0x01;
pub(super) const FLAG_Z: u8 = 0x02;
pub(super) const FLAG_I: u8 = 0x04;
pub(super) const FLAG_D: u8 = 0x08;
pub(super) const FLAG_X: u8 = 0x10;
pub(super) const FLAG_M: u8 = 0x20;
pub(super) const FLAG_V: u8 = 0x40;
pub(super) const FLAG_N: u8 = 0x80;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CpuError {
    #[error("unimplemented 65C816 opcode 0x{opcode:02X} at {pbr:02X}:{pc:04X}")]
    UnimplementedOpcode { pbr: u8, pc: u16, opcode: u8 },
    #[error("CPU executed STP and halted")]
    Stopped,
    #[error("frame instruction cap ({limit}) exhausted at {pbr:02X}:{pc:04X}")]
    InstructionLimitExceeded { limit: usize, pbr: u8, pc: u16 },
}

#[derive(Debug, Clone, Copy)]
pub(super) enum AddrMode {
    Imm,
    Dp,
    DpX,
    DpY,
    Abs,
    AbsX,
    AbsY,
    Long,
    LongX,
    DpInd,
    DpIndY,
    DpIndLong,
    DpIndLongY,
    SrS,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum ShiftOp {
    Asl,
    Lsr,
    Rol,
    Ror,
}

/// Pure-Rust deterministic WDC 65C816 CPU supporting 8-bit emulation and 16-bit native modes.
#[derive(Debug, Clone)]
pub struct Cpu65816 {
    pub a: u16,
    pub x: u16,
    pub y: u16,
    pub s: u16,
    pub d: u16,
    pub dbr: u8,
    pub pbr: u8,
    pub pc: u16,
    pub p: u8,
    pub emulation: bool,
    pub waiting_for_irq: bool,
    pub stopped: bool,
    pub cycles: u64,
    pub master_clocks: u64,
}

impl Default for Cpu65816 {
    fn default() -> Self {
        Self {
            a: 0,
            x: 0,
            y: 0,
            s: 0x01FF,
            d: 0,
            dbr: 0,
            pbr: 0,
            pc: 0,
            p: FLAG_M | FLAG_X | FLAG_I,
            emulation: true,
            waiting_for_irq: false,
            stopped: false,
            cycles: 0,
            master_clocks: 0,
        }
    }
}

impl Cpu65816 {
    pub fn reset(&mut self, bus: &mut SnesBus) {
        *self = Self::default();
        self.pc = bus.read_u16(0x00_FFFC);
    }

    pub fn is_8bit_a(&self) -> bool {
        self.emulation || (self.p & FLAG_M) != 0
    }

    pub fn is_8bit_xy(&self) -> bool {
        self.emulation || (self.p & FLAG_X) != 0
    }

    pub fn trigger_nmi(&mut self, bus: &mut SnesBus) {
        if self.stopped {
            return;
        }
        self.waiting_for_irq = false;
        bus.begin_cpu_step();
        let nmi_cycles: u32 = if self.emulation {
            self.push_u16(bus, self.pc);
            self.push_u8(bus, self.p & !FLAG_X);
            self.set_flag(FLAG_I, true);
            self.set_flag(FLAG_D, false);
            self.pbr = 0;
            self.pc = bus.read_u16(0x00_FFFA);
            7
        } else {
            self.push_u8(bus, self.pbr);
            self.push_u16(bus, self.pc);
            self.push_u8(bus, self.p);
            self.set_flag(FLAG_I, true);
            self.set_flag(FLAG_D, false);
            self.pbr = 0;
            self.pc = bus.read_u16(0x00_FFEA);
            8
        };
        let (bus_accesses, bus_clocks) = bus.take_cpu_step_clocks();
        let internal = nmi_cycles.saturating_sub(bus_accesses);
        self.cycles += u64::from(nmi_cycles);
        self.master_clocks += bus_clocks + u64::from(internal) * 6;
    }

    pub fn step(&mut self, bus: &mut SnesBus) -> Result<u32, CpuError> {
        if self.stopped {
            return Err(CpuError::Stopped);
        }
        if self.waiting_for_irq {
            self.cycles += 2;
            self.master_clocks += 12;
            return Ok(2);
        }

        bus.begin_cpu_step();
        let op_pc = self.pc;
        let op = self.fetch_u8(bus);
        let cycles = self.exec_opcode(bus, op, op_pc)?;
        let (bus_accesses, bus_clocks) = bus.take_cpu_step_clocks();
        let internal = cycles.saturating_sub(bus_accesses);
        self.cycles += u64::from(cycles);
        self.master_clocks += bus_clocks + u64::from(internal) * 6;
        Ok(cycles)
    }

    fn exec_opcode(&mut self, bus: &mut SnesBus, op: u8, op_pc: u16) -> Result<u32, CpuError> {
        let x16 = !self.is_8bit_xy();
        let cycles = match op {
            0xEA => 2, // NOP
            0xCB => {
                self.waiting_for_irq = true;
                3
            }
            0xDB => {
                self.stopped = true;
                3
            }
            0x18 => {
                self.set_flag(FLAG_C, false);
                2
            }
            0x38 => {
                self.set_flag(FLAG_C, true);
                2
            }
            0x58 => {
                self.set_flag(FLAG_I, false);
                2
            }
            0x78 => {
                self.set_flag(FLAG_I, true);
                2
            }
            0xB8 => {
                self.set_flag(FLAG_V, false);
                2
            }
            0xD8 => {
                self.set_flag(FLAG_D, false);
                2
            }
            0xF8 => {
                self.set_flag(FLAG_D, true);
                2
            }
            0xC2 => {
                let mask = self.fetch_u8(bus);
                self.p &= !mask;
                self.enforce_register_widths();
                3
            }
            0xE2 => {
                let mask = self.fetch_u8(bus);
                self.p |= mask;
                self.enforce_register_widths();
                3
            }
            0xFB => {
                let old_c = (self.p & FLAG_C) != 0;
                self.set_flag(FLAG_C, self.emulation);
                self.emulation = old_c;
                self.enforce_register_widths();
                2
            }

            // Transfers & Stack
            0xAA => {
                self.transfer_to_xy(self.a, true);
                2
            }
            0xA8 => {
                self.transfer_to_xy(self.a, false);
                2
            }
            0x8A => {
                self.transfer_to_a(self.x);
                2
            }
            0x98 => {
                self.transfer_to_a(self.y);
                2
            }
            0x9B => {
                self.transfer_to_xy(self.x, false);
                2
            }
            0xBB => {
                self.transfer_to_xy(self.y, true);
                2
            }
            0x9A => {
                self.s = if self.emulation {
                    0x0100 | (self.x & 0x00FF)
                } else {
                    self.x
                };
                2
            }
            0xBA => {
                self.transfer_to_xy(self.s, true);
                2
            }
            0x5B => {
                self.d = self.a;
                self.update_nz16(self.d);
                2
            }
            0x7B => {
                self.a = self.d;
                self.update_nz16(self.a);
                2
            }
            0x1B => {
                self.s = if self.emulation {
                    0x0100 | (self.a & 0x00FF)
                } else {
                    self.a
                };
                2
            }
            0x3B => {
                self.a = self.s;
                self.update_nz16(self.a);
                2
            }
            0xEB => {
                let lo = self.a & 0x00FF;
                let hi = self.a >> 8;
                self.a = (lo << 8) | hi;
                self.update_nz8(hi as u8);
                3
            }
            0x48 => self.push_a(bus),
            0x68 => self.pull_a(bus),
            0xDA => self.push_xy(bus, self.x),
            0xFA => {
                self.x = self.pull_xy(bus);
                4 + u32::from(x16)
            }
            0x5A => self.push_xy(bus, self.y),
            0x7A => {
                self.y = self.pull_xy(bus);
                4 + u32::from(x16)
            }
            0x08 => {
                self.push_u8(bus, self.p);
                3
            }
            0x28 => {
                self.p = self.pull_u8(bus);
                self.enforce_register_widths();
                4
            }
            0x8B => {
                self.push_u8(bus, self.dbr);
                3
            }
            0xAB => {
                self.dbr = self.pull_u8(bus);
                self.update_nz8(self.dbr);
                4
            }
            0x0B => {
                self.push_u16(bus, self.d);
                4
            }
            0x2B => {
                self.d = self.pull_u16(bus);
                self.update_nz16(self.d);
                5
            }
            0x4B => {
                self.push_u8(bus, self.pbr);
                3
            }
            0xF4 => {
                let val = self.fetch_u16(bus);
                self.push_u16(bus, val);
                5
            }

            // LDA
            0xA9 => self.op_lda(bus, AddrMode::Imm),
            0xA5 => self.op_lda(bus, AddrMode::Dp),
            0xB5 => self.op_lda(bus, AddrMode::DpX),
            0xAD => self.op_lda(bus, AddrMode::Abs),
            0xBD => self.op_lda(bus, AddrMode::AbsX),
            0xB9 => self.op_lda(bus, AddrMode::AbsY),
            0xAF => self.op_lda(bus, AddrMode::Long),
            0xBF => self.op_lda(bus, AddrMode::LongX),
            0xB2 => self.op_lda(bus, AddrMode::DpInd),
            0xB1 => self.op_lda(bus, AddrMode::DpIndY),
            0xA7 => self.op_lda(bus, AddrMode::DpIndLong),
            0xB7 => self.op_lda(bus, AddrMode::DpIndLongY),
            0xA3 => self.op_lda(bus, AddrMode::SrS),

            // LDX / LDY
            0xA2 => self.op_ldxy(bus, AddrMode::Imm, true),
            0xA6 => self.op_ldxy(bus, AddrMode::Dp, true),
            0xB6 => self.op_ldxy(bus, AddrMode::DpY, true),
            0xAE => self.op_ldxy(bus, AddrMode::Abs, true),
            0xBE => self.op_ldxy(bus, AddrMode::AbsY, true),
            0xA0 => self.op_ldxy(bus, AddrMode::Imm, false),
            0xA4 => self.op_ldxy(bus, AddrMode::Dp, false),
            0xB4 => self.op_ldxy(bus, AddrMode::DpX, false),
            0xAC => self.op_ldxy(bus, AddrMode::Abs, false),
            0xBC => self.op_ldxy(bus, AddrMode::AbsX, false),

            // STA / STX / STY / STZ
            0x85 => self.op_sta(bus, AddrMode::Dp),
            0x95 => self.op_sta(bus, AddrMode::DpX),
            0x8D => self.op_sta(bus, AddrMode::Abs),
            0x9D => self.op_sta(bus, AddrMode::AbsX),
            0x99 => self.op_sta(bus, AddrMode::AbsY),
            0x8F => self.op_sta(bus, AddrMode::Long),
            0x9F => self.op_sta(bus, AddrMode::LongX),
            0x92 => self.op_sta(bus, AddrMode::DpInd),
            0x91 => self.op_sta(bus, AddrMode::DpIndY),
            0x87 => self.op_sta(bus, AddrMode::DpIndLong),
            0x97 => self.op_sta(bus, AddrMode::DpIndLongY),
            0x83 => self.op_sta(bus, AddrMode::SrS),
            0x86 => self.op_stxy(bus, AddrMode::Dp, self.x),
            0x96 => self.op_stxy(bus, AddrMode::DpY, self.x),
            0x8E => self.op_stxy(bus, AddrMode::Abs, self.x),
            0x84 => self.op_stxy(bus, AddrMode::Dp, self.y),
            0x94 => self.op_stxy(bus, AddrMode::DpX, self.y),
            0x8C => self.op_stxy(bus, AddrMode::Abs, self.y),
            0x64 => self.op_stz(bus, AddrMode::Dp),
            0x74 => self.op_stz(bus, AddrMode::DpX),
            0x9C => self.op_stz(bus, AddrMode::Abs),
            0x9E => self.op_stz(bus, AddrMode::AbsX),

            // ADC / SBC
            0x69 => self.op_adc(bus, AddrMode::Imm),
            0x65 => self.op_adc(bus, AddrMode::Dp),
            0x75 => self.op_adc(bus, AddrMode::DpX),
            0x6D => self.op_adc(bus, AddrMode::Abs),
            0x7D => self.op_adc(bus, AddrMode::AbsX),
            0x79 => self.op_adc(bus, AddrMode::AbsY),
            0x6F => self.op_adc(bus, AddrMode::Long),
            0x7F => self.op_adc(bus, AddrMode::LongX),
            0xE9 => self.op_sbc(bus, AddrMode::Imm),
            0xE5 => self.op_sbc(bus, AddrMode::Dp),
            0xF5 => self.op_sbc(bus, AddrMode::DpX),
            0xED => self.op_sbc(bus, AddrMode::Abs),
            0xFD => self.op_sbc(bus, AddrMode::AbsX),
            0xF9 => self.op_sbc(bus, AddrMode::AbsY),
            0xEF => self.op_sbc(bus, AddrMode::Long),
            0xFF => self.op_sbc(bus, AddrMode::LongX),

            // AND / ORA / EOR / BIT
            0x29 => self.op_logic(bus, AddrMode::Imm, |a, b| a & b),
            0x25 => self.op_logic(bus, AddrMode::Dp, |a, b| a & b),
            0x35 => self.op_logic(bus, AddrMode::DpX, |a, b| a & b),
            0x2D => self.op_logic(bus, AddrMode::Abs, |a, b| a & b),
            0x3D => self.op_logic(bus, AddrMode::AbsX, |a, b| a & b),
            0x39 => self.op_logic(bus, AddrMode::AbsY, |a, b| a & b),
            0x2F => self.op_logic(bus, AddrMode::Long, |a, b| a & b),
            0x09 => self.op_logic(bus, AddrMode::Imm, |a, b| a | b),
            0x05 => self.op_logic(bus, AddrMode::Dp, |a, b| a | b),
            0x15 => self.op_logic(bus, AddrMode::DpX, |a, b| a | b),
            0x0D => self.op_logic(bus, AddrMode::Abs, |a, b| a | b),
            0x1D => self.op_logic(bus, AddrMode::AbsX, |a, b| a | b),
            0x19 => self.op_logic(bus, AddrMode::AbsY, |a, b| a | b),
            0x0F => self.op_logic(bus, AddrMode::Long, |a, b| a | b),
            0x49 => self.op_logic(bus, AddrMode::Imm, |a, b| a ^ b),
            0x45 => self.op_logic(bus, AddrMode::Dp, |a, b| a ^ b),
            0x55 => self.op_logic(bus, AddrMode::DpX, |a, b| a ^ b),
            0x4D => self.op_logic(bus, AddrMode::Abs, |a, b| a ^ b),
            0x5D => self.op_logic(bus, AddrMode::AbsX, |a, b| a ^ b),
            0x59 => self.op_logic(bus, AddrMode::AbsY, |a, b| a ^ b),
            0x4F => self.op_logic(bus, AddrMode::Long, |a, b| a ^ b),
            0x89 => self.op_bit_imm(bus),
            0x24 => self.op_bit_mem(bus, AddrMode::Dp),
            0x2C => self.op_bit_mem(bus, AddrMode::Abs),
            0x04 => self.op_tsb_trb(bus, AddrMode::Dp, true),
            0x0C => self.op_tsb_trb(bus, AddrMode::Abs, true),
            0x14 => self.op_tsb_trb(bus, AddrMode::Dp, false),
            0x1C => self.op_tsb_trb(bus, AddrMode::Abs, false),

            // CMP / CPX / CPY
            0xC9 => self.op_cmp_a(bus, AddrMode::Imm),
            0xC5 => self.op_cmp_a(bus, AddrMode::Dp),
            0xD5 => self.op_cmp_a(bus, AddrMode::DpX),
            0xCD => self.op_cmp_a(bus, AddrMode::Abs),
            0xDD => self.op_cmp_a(bus, AddrMode::AbsX),
            0xD9 => self.op_cmp_a(bus, AddrMode::AbsY),
            0xCF => self.op_cmp_a(bus, AddrMode::Long),
            0xE0 => self.op_cmp_xy(bus, AddrMode::Imm, self.x),
            0xE4 => self.op_cmp_xy(bus, AddrMode::Dp, self.x),
            0xEC => self.op_cmp_xy(bus, AddrMode::Abs, self.x),
            0xC0 => self.op_cmp_xy(bus, AddrMode::Imm, self.y),
            0xC4 => self.op_cmp_xy(bus, AddrMode::Dp, self.y),
            0xCC => self.op_cmp_xy(bus, AddrMode::Abs, self.y),

            // INC / DEC / Shifts
            0x1A => self.op_inc_dec_a(1),
            0x3A => self.op_inc_dec_a(-1),
            0xE6 => self.op_inc_dec_mem(bus, AddrMode::Dp, 1),
            0xF6 => self.op_inc_dec_mem(bus, AddrMode::DpX, 1),
            0xEE => self.op_inc_dec_mem(bus, AddrMode::Abs, 1),
            0xFE => self.op_inc_dec_mem(bus, AddrMode::AbsX, 1),
            0xC6 => self.op_inc_dec_mem(bus, AddrMode::Dp, -1),
            0xD6 => self.op_inc_dec_mem(bus, AddrMode::DpX, -1),
            0xCE => self.op_inc_dec_mem(bus, AddrMode::Abs, -1),
            0xDE => self.op_inc_dec_mem(bus, AddrMode::AbsX, -1),
            0xE8 => {
                self.x = self.inc_dec_xy(self.x, 1);
                2
            }
            0xCA => {
                self.x = self.inc_dec_xy(self.x, -1);
                2
            }
            0xC8 => {
                self.y = self.inc_dec_xy(self.y, 1);
                2
            }
            0x88 => {
                self.y = self.inc_dec_xy(self.y, -1);
                2
            }

            0x0A => self.op_shift_a(ShiftOp::Asl),
            0x06 => self.op_shift_mem(bus, AddrMode::Dp, ShiftOp::Asl),
            0x0E => self.op_shift_mem(bus, AddrMode::Abs, ShiftOp::Asl),
            0x4A => self.op_shift_a(ShiftOp::Lsr),
            0x46 => self.op_shift_mem(bus, AddrMode::Dp, ShiftOp::Lsr),
            0x4E => self.op_shift_mem(bus, AddrMode::Abs, ShiftOp::Lsr),
            0x2A => self.op_shift_a(ShiftOp::Rol),
            0x26 => self.op_shift_mem(bus, AddrMode::Dp, ShiftOp::Rol),
            0x2E => self.op_shift_mem(bus, AddrMode::Abs, ShiftOp::Rol),
            0x6A => self.op_shift_a(ShiftOp::Ror),
            0x66 => self.op_shift_mem(bus, AddrMode::Dp, ShiftOp::Ror),
            0x6E => self.op_shift_mem(bus, AddrMode::Abs, ShiftOp::Ror),

            // Branches & Control Flow
            0x80 => self.branch(bus, true),
            0x82 => {
                let rel = self.fetch_u16(bus) as i16;
                self.pc = self.pc.wrapping_add_signed(rel);
                4
            }
            0xF0 => self.branch(bus, (self.p & FLAG_Z) != 0),
            0xD0 => self.branch(bus, (self.p & FLAG_Z) == 0),
            0xB0 => self.branch(bus, (self.p & FLAG_C) != 0),
            0x90 => self.branch(bus, (self.p & FLAG_C) == 0),
            0x30 => self.branch(bus, (self.p & FLAG_N) != 0),
            0x10 => self.branch(bus, (self.p & FLAG_N) == 0),
            0x70 => self.branch(bus, (self.p & FLAG_V) != 0),
            0x50 => self.branch(bus, (self.p & FLAG_V) == 0),
            0x4C => {
                self.pc = self.fetch_u16(bus);
                3
            }
            0x5C => {
                let target = self.fetch_u24(bus);
                self.pc = (target & 0xFFFF) as u16;
                self.pbr = ((target >> 16) & 0xFF) as u8;
                4
            }
            0x6C => {
                let ptr = self.fetch_u16(bus);
                self.pc = bus.read_u16(u32::from(ptr));
                5
            }
            0x20 => {
                let target = self.fetch_u16(bus);
                let ret = self.pc.wrapping_sub(1);
                self.push_u16(bus, ret);
                self.pc = target;
                6
            }
            0x22 => {
                let target = self.fetch_u24(bus);
                let ret = self.pc.wrapping_sub(1);
                self.push_u8(bus, self.pbr);
                self.push_u16(bus, ret);
                self.pc = (target & 0xFFFF) as u16;
                self.pbr = ((target >> 16) & 0xFF) as u8;
                8
            }
            0x60 => {
                let ret = self.pull_u16(bus);
                self.pc = ret.wrapping_add(1);
                6
            }
            0x6B => {
                let ret = self.pull_u16(bus);
                self.pbr = self.pull_u8(bus);
                self.pc = ret.wrapping_add(1);
                6
            }
            0x40 => {
                let was_emulation = self.emulation;
                self.p = self.pull_u8(bus);
                self.pc = self.pull_u16(bus);
                if !was_emulation {
                    self.pbr = self.pull_u8(bus);
                }
                self.enforce_register_widths();
                if was_emulation { 6 } else { 7 }
            }

            opcode => {
                return Err(CpuError::UnimplementedOpcode {
                    pbr: self.pbr,
                    pc: op_pc,
                    opcode,
                });
            }
        };
        Ok(cycles)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_bus_with_reset(code_addr: u16, bytes: &[u8]) -> SnesBus {
        let mut rom = vec![0u8; 0x1_0000];
        let base = usize::from(code_addr);
        rom[base..base + bytes.len()].copy_from_slice(bytes);
        let [lo, hi] = code_addr.to_le_bytes();
        rom[0xFFFC] = lo;
        rom[0xFFFD] = hi;
        SnesBus::new(rom)
    }

    #[test]
    fn cpu_switches_to_native_16bit_runs_hw_multiply_and_handles_vblank_nmi() {
        let code: Vec<u8> = vec![
            0x18, // CLC
            0xFB, // XCE -> native mode
            0xC2, 0x30, // REP #$30 -> 16-bit A/X/Y
            0x18, // CLC (XCE leaves old E=1 in C)
            0xA9, 0x34, 0x12, // LDA #$1234
            0x69, 0xCC, 0x00, // ADC #$00CC -> #$1300
            0x8F, 0x00, 0x00, 0x7F, // STA $7F0000
            0xE2, 0x20, // SEP #$20 -> 8-bit A
            0xA9, 0x0E, // LDA #14
            0x8D, 0x02, 0x42, // STA $4202
            0xA9, 0x03, // LDA #3
            0x8D, 0x03, 0x42, // STA $4203 -> rdmpy = 42
            0xC2, 0x20, // REP #$20
            0xAD, 0x16, 0x42, // LDA $4216 -> 42
            0x8F, 0x02, 0x00, 0x7F, // STA $7F0002
            0xCB, // WAI (wakes on NMI)
            0x80, 0xFE, // BRA self
        ];
        let mut bus = test_bus_with_reset(0x8000, &code);
        let nmi_code: [u8; 7] = [0xA9, 0xAA, 0x00, 0x8F, 0x04, 0x00, 0x7F];
        let mut rom = bus.rom().to_vec();
        rom[0x9000..0x9007].copy_from_slice(&nmi_code);
        rom[0x9007] = 0x40; // RTI
        rom[0xFFEA] = 0x00;
        rom[0xFFEB] = 0x90;
        bus = SnesBus::new(rom);

        let mut cpu = Cpu65816::default();
        cpu.reset(&mut bus);
        assert!(cpu.emulation);
        assert_eq!(cpu.pc, 0x8000);

        for _ in 0..20 {
            cpu.step(&mut bus).expect("cpu step");
            if cpu.waiting_for_irq {
                break;
            }
        }
        assert!(cpu.waiting_for_irq);
        assert!(!cpu.emulation);
        assert_eq!(bus.read_u16(0x7F_0000), 0x1300);
        assert_eq!(bus.read_u16(0x7F_0002), 42);

        cpu.trigger_nmi(&mut bus);
        assert!(!cpu.waiting_for_irq);
        for _ in 0..5 {
            cpu.step(&mut bus).expect("nmi step");
        }
        assert_eq!(bus.read_u8(0x7F_0004), 0xAA);
    }

    #[test]
    fn reports_unimplemented_opcode_with_address_context() {
        let mut bus = test_bus_with_reset(0x8000, &[0x42]); // WDM
        let mut cpu = Cpu65816::default();
        cpu.reset(&mut bus);
        let err = cpu.step(&mut bus).expect_err("expected unimplemented");
        assert_eq!(
            err,
            CpuError::UnimplementedOpcode {
                pbr: 0,
                pc: 0x8000,
                opcode: 0x42
            }
        );
    }

    #[test]
    fn tracks_instruction_specific_65c816_cycles() {
        // $8000: CLC; XCE; REP #$30; NOP; LDA #$1234; STA $7E0200; BEQ +2 (not taken); BRA +1; NOP; JSR $8020
        // $8020: RTS
        let mut rom = vec![0u8; 0x1_0000];
        let main: [u8; 19] = [
            0x18, // CLC (2)
            0xFB, // XCE (2)
            0xC2, 0x30, // REP #$30 (3) -> 16-bit A/X/Y
            0xEA, // NOP (2)
            0xA9, 0x34, 0x12, // LDA #$1234 (3 in 16-bit)
            0x8F, 0x00, 0x02, 0x7E, // STA $7E0200 (6 in 16-bit long)
            0xF0, 0x02, // BEQ +2 (2, untaken since A != 0)
            0x80, 0x01, // BRA +1 (3, taken, skips NOP)
            0xEA, // skipped NOP
            0x20, 0x20, // placeholder for 3-byte JSR $8020 (need 20 20 80)
        ];
        rom[0x8000..0x8000 + 17].copy_from_slice(&main[..17]);
        rom[0x8011..0x8014].copy_from_slice(&[0x20, 0x20, 0x80]); // JSR $8020 (6)
        rom[0x8020] = 0x60; // RTS (6)
        rom[0xFFFC] = 0x00;
        rom[0xFFFD] = 0x80;

        let mut bus = SnesBus::new(rom);
        let mut cpu = Cpu65816::default();
        cpu.reset(&mut bus);

        let expected = [2, 2, 3, 2, 3, 6, 2, 3, 6, 6];
        let actual: Vec<u32> = (0..expected.len())
            .map(|_| cpu.step(&mut bus).expect("cpu step"))
            .collect();
        assert_eq!(actual, expected);
        assert_eq!(
            cpu.cycles,
            expected.iter().map(|&c| u64::from(c)).sum::<u64>()
        );
        assert_eq!(bus.read_u16(0x7E_0200), 0x1234);
        assert_eq!(cpu.pc, 0x8014);
    }

    #[test]
    fn accounts_for_indexed_read_page_cross_and_16bit_index_penalties() {
        let code: [u8; 32] = [
            0x18, // CLC (2)
            0xFB, // XCE (2)
            0xE2, 0x30, // SEP #$30 (3) -> 8-bit A/X/Y
            0xA2, 0x10, // LDX #$10 (2)
            0xBD, 0x00, 0x02, // LDA $0200,X (4, 8-bit X, no page cross)
            0xA2, 0x20, // LDX #$20 (2)
            0xBD, 0xF0, 0x02, // LDA $02F0,X (5, 8-bit X, page cross)
            0xA0, 0x20, // LDY #$20 (2)
            0xB9, 0xF0, 0x02, // LDA $02F0,Y (5, 8-bit Y, page cross)
            0xB1, 0x10, // LDA ($10),Y (6, DP=$10->$02F0 + $20, page cross)
            0xC2, 0x10, // REP #$10 (3) -> 16-bit X/Y, 8-bit A
            0xA2, 0x01, 0x00, // LDX #$0001 (3)
            0xBD, 0x00, 0x02, // LDA $0200,X (5, 16-bit X penalty even without page cross)
            0xC2, 0x30, // REP #$30 (3) -> 16-bit A/X/Y
            // LDA $0200,X appended below -> 35 bytes total (6, 16-bit A + 16-bit X)
            0xEA,
        ];
        let mut full = code[..31].to_vec();
        full.extend_from_slice(&[0xBD, 0x00, 0x02]);
        let mut bus = test_bus_with_reset(0x8000, &full);
        bus.write_u16(0x00_0010, 0x02F0);
        bus.write_u8(0x00_0210, 0x11);
        bus.write_u8(0x00_0310, 0x22);
        bus.write_u16(0x00_0201, 0xCAFE);

        let mut cpu = Cpu65816::default();
        cpu.reset(&mut bus);

        let expected = [2, 2, 3, 2, 4, 2, 5, 2, 5, 6, 3, 3, 5, 3, 6];
        let actual: Vec<u32> = (0..expected.len())
            .map(|_| cpu.step(&mut bus).expect("cpu step"))
            .collect();
        assert_eq!(actual, expected);
        assert_eq!(cpu.a, 0xCAFE);
    }

    #[test]
    fn tracks_snes_master_clocks_for_slow_fast_xslow_and_memsel() {
        let mut rom = vec![0u8; pendulum_importer::HIROM_4MB_SIZE];
        // SlowROM bank $00 at $8000: NOP (14); LDA $4016 (36); LDA $4218 (30); JML $808020 (32)
        let bank00: [u8; 11] = [
            0xEA, // NOP
            0xAD, 0x16, 0x40, // LDA $4016 (XSlow 12 master clocks)
            0xAD, 0x18, 0x42, // LDA $4218 (Fast 6 master clocks)
            0x5C, 0x20, 0x80, 0x80, // JML $808020
        ];
        rom[0x8000..0x8000 + bank00.len()].copy_from_slice(&bank00);
        // HiROM bank $80 mirror at $80:8020: NOP (14 before MEMSEL); LDA #$01 (16); STA $420D (30); NOP (12 after MEMSEL)
        let bank80: [u8; 7] = [
            0xEA, // NOP (MEMSEL=0 => 8+6=14)
            0xA9, 0x01, // LDA #$01 (2*8=16)
            0x8D, 0x0D, 0x42, // STA $420D (3*8+6=30, enables FastROM!)
            0xEA, // NOP (MEMSEL=1 => 6+6=12)
        ];
        rom[0x8020..0x8020 + bank80.len()].copy_from_slice(&bank80);
        rom[0xFFFC..0xFFFE].copy_from_slice(&0x8000u16.to_le_bytes());

        let mut bus = SnesBus::new(rom);
        let mut cpu = Cpu65816::default();
        cpu.reset(&mut bus);

        let expected_clocks = [14u64, 36, 30, 32, 14, 16, 30, 12];
        let mut deltas = Vec::with_capacity(expected_clocks.len());
        for _ in expected_clocks {
            let before = cpu.master_clocks;
            cpu.step(&mut bus).expect("cpu step");
            deltas.push(cpu.master_clocks.saturating_sub(before));
        }
        assert_eq!(deltas, expected_clocks);
    }

    #[test]
    fn wraps_direct_page_indexed_and_indirect_pointers_in_emulation_mode() {
        let code: [u8; 19] = [
            0xA2, 0x02, // LDX #$02
            0xB5, 0xFE, // LDA $FE,X -> emulation $0000 = 0x02 (not $0100 = 0x03)
            0xA0, 0x02, // LDY #$02
            0xB6, 0xFF, // LDX $FF,Y -> emulation $0001 = 0xCC (not $0101 = 0xDD)
            0xB2, 0xFF, // LDA ($FF) -> ptr at $FF/$00 = $0234 => 0x5A (not $0334)
            0xA0, 0x01, // LDY #$01
            0xB1, 0xFF, // LDA ($FF),Y -> $0234 + 1 = $0235 => 0x6B (not $0335)
            0x18, 0xFB, // CLC; XCE -> native mode
            0xE2, 0x30, // SEP #$30 -> 8-bit A/X/Y, D=$0000
            // Next 4 bytes appended below: LDX #$02; LDA $FE,X -> native $0100 = 0x03
            0xEA,
        ];
        let mut full = code[..18].to_vec();
        full.extend_from_slice(&[0xA2, 0x02, 0xB5, 0xFE]);

        let mut bus = test_bus_with_reset(0x8000, &full);
        bus.write_u8(0x00_0000, 0x02);
        bus.write_u8(0x00_0100, 0x03);
        bus.write_u8(0x00_0001, 0xCC);
        bus.write_u8(0x00_0101, 0xDD);
        bus.write_u8(0x00_00FF, 0x34);
        bus.write_u8(0x00_0234, 0x5A);
        bus.write_u8(0x00_0334, 0x99);
        bus.write_u8(0x00_0235, 0x6B);
        bus.write_u8(0x00_0335, 0x77);

        let mut cpu = Cpu65816::default();
        cpu.reset(&mut bus);

        cpu.step(&mut bus).expect("LDX #2");
        cpu.step(&mut bus).expect("LDA $FE,X (emu)");
        assert_eq!(cpu.a & 0xFF, 0x02, "emulation DpX must wrap within page");

        cpu.step(&mut bus).expect("LDY #2");
        cpu.step(&mut bus).expect("LDX $FF,Y (emu)");
        assert_eq!(cpu.x & 0xFF, 0xCC, "emulation DpY must wrap within page");

        cpu.step(&mut bus).expect("LDA ($FF) (emu)");
        assert_eq!(cpu.a & 0xFF, 0x5A, "emulation DpInd pointer must wrap");

        cpu.step(&mut bus).expect("LDY #1");
        cpu.step(&mut bus).expect("LDA ($FF),Y (emu)");
        assert_eq!(cpu.a & 0xFF, 0x6B, "emulation DpIndY pointer must wrap");

        for _ in 0..5 {
            cpu.step(&mut bus).expect("native step");
        }
        assert!(!cpu.emulation);
        assert_eq!(cpu.a & 0xFF, 0x03, "native DpX must cross into $0100");
    }

    #[test]
    fn sets_overflow_flag_for_16bit_decimal_subtraction() {
        let code: [u8; 28] = [
            0x18, 0xFB, // CLC; XCE -> native
            0xC2, 0x30, // REP #$30 -> 16-bit A/X/Y
            0xF8, // SED -> decimal mode
            // Case 1: $8000 - $0001 = $7999, C=1, V=1
            0xB8, // CLV
            0x38, // SEC
            0xA9, 0x00, 0x80, // LDA #$8000
            0xE9, 0x01, 0x00, // SBC #$0001
            // Case 2: $5000 - $2000 = $3000, C=1, V=0 (clears prior V!)
            0x38, // SEC
            0xA9, 0x00, 0x50, // LDA #$5000
            0xE9, 0x00, 0x20, // SBC #$2000
            // Case 3: $7999 - $8000 = $9999, C=0, V=1
            0x38, // SEC
            0xA9, 0x99, 0x79, // LDA #$7999
            0xE9, 0x00, 0x80, // SBC #$8000
            0xEA, // pad
        ];
        let mut bus = test_bus_with_reset(0x8000, &code[..27]);
        let mut cpu = Cpu65816::default();
        cpu.reset(&mut bus);

        for _ in 0..8 {
            cpu.step(&mut bus).expect("case 1");
        }
        assert_eq!(cpu.a, 0x7999);
        assert_ne!(cpu.p & FLAG_C, 0);
        assert_ne!(cpu.p & FLAG_V, 0, "expected V=1 on $8000 - $0001");

        for _ in 0..3 {
            cpu.step(&mut bus).expect("case 2");
        }
        assert_eq!(cpu.a, 0x3000);
        assert_ne!(cpu.p & FLAG_C, 0);
        assert_eq!(cpu.p & FLAG_V, 0, "expected V=0 on $5000 - $2000");

        for _ in 0..3 {
            cpu.step(&mut bus).expect("case 3");
        }
        assert_eq!(cpu.a, 0x9999);
        assert_eq!(cpu.p & FLAG_C, 0);
        assert_ne!(cpu.p & FLAG_V, 0, "expected V=1 on $7999 - $8000");
    }

    #[test]
    fn decimal_adc_v_flag_and_abs_indexed_bank_crossing_match_65c816_hardware() {
        let mut rom = vec![0u8; pendulum_importer::HIROM_4MB_SIZE];
        rom[0x00_0000] = 0x11; // $C0:0000 (wrapped same bank)
        rom[0x01_0000] = 0x77; // $C1:0000 (next bank across $FFFF boundary)

        let code: [u8; 16] = [
            0xF8, // SED
            0x18, // CLC
            0xA9, 0x79, // LDA #$79
            0x69, 0x01, // ADC #$01 -> BCD 0x80 with V=1 per 65C816 BCD carry propagation
            0xA9, 0xC0, // LDA #$C0
            0x48, // PHA
            0xAB, // PLB -> DBR = 0xC0
            0xA2, 0x01, // LDX #$01
            0xBD, 0xFF, 0xFF, // LDA $FFFF,X -> reads $C1:0000 (0x77), leaving DBR=0xC0
            0xEA,
        ];
        rom[0x8000..0x8000 + code.len() - 1].copy_from_slice(&code[..code.len() - 1]);
        rom[0xFFFC..0xFFFE].copy_from_slice(&0x8000u16.to_le_bytes());

        let mut bus = SnesBus::new(rom);
        let mut cpu = Cpu65816::default();
        cpu.reset(&mut bus);

        // Step SED; CLC; LDA #$79; ADC #$01
        for _ in 0..4 {
            cpu.step(&mut bus).expect("bcd adc step");
        }
        assert_eq!(cpu.a & 0xFF, 0x80);
        assert_ne!(
            cpu.p & FLAG_V,
            0,
            "65C816 decimal ADC latches V after lower-nibble carry"
        );

        // Step LDA #$C0; PHA; PLB; LDX #$01; LDA $FFFF,X
        for _ in 0..5 {
            cpu.step(&mut bus).expect("abs indexed bank cross step");
        }
        assert_eq!(cpu.dbr, 0xC0);
        assert_eq!(
            cpu.a & 0xFF,
            0x77,
            "65C816 abs,X crosses DBR bank boundary without wrapping to $C0:0000"
        );
    }
}
