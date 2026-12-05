use crate::bus::SnesBus;

use super::{AddrMode, Cpu65816, FLAG_C, FLAG_D, FLAG_M, FLAG_N, FLAG_V, FLAG_X, FLAG_Z, ShiftOp};

impl Cpu65816 {
    pub(super) fn enforce_register_widths(&mut self) {
        if self.emulation {
            self.p |= FLAG_M | FLAG_X;
            self.s = 0x0100 | (self.s & 0x00FF);
            self.x &= 0x00FF;
            self.y &= 0x00FF;
        } else if self.is_8bit_xy() {
            self.x &= 0x00FF;
            self.y &= 0x00FF;
        }
    }

    pub(super) fn set_flag(&mut self, mask: u8, on: bool) {
        if on {
            self.p |= mask;
        } else {
            self.p &= !mask;
        }
    }

    pub(super) fn eff_x(&self) -> u16 {
        if self.is_8bit_xy() {
            self.x & 0x00FF
        } else {
            self.x
        }
    }

    pub(super) fn eff_y(&self) -> u16 {
        if self.is_8bit_xy() {
            self.y & 0x00FF
        } else {
            self.y
        }
    }

    pub(super) fn fetch_u8(&mut self, bus: &mut SnesBus) -> u8 {
        let addr = (u32::from(self.pbr) << 16) | u32::from(self.pc);
        self.pc = self.pc.wrapping_add(1);
        bus.read_u8(addr)
    }

    pub(super) fn fetch_u16(&mut self, bus: &mut SnesBus) -> u16 {
        let lo = self.fetch_u8(bus);
        let hi = self.fetch_u8(bus);
        u16::from_le_bytes([lo, hi])
    }

    pub(super) fn fetch_u24(&mut self, bus: &mut SnesBus) -> u32 {
        let lo = u32::from(self.fetch_u8(bus));
        let mid = u32::from(self.fetch_u8(bus));
        let hi = u32::from(self.fetch_u8(bus));
        lo | (mid << 8) | (hi << 16)
    }

    pub(super) fn push_u8(&mut self, bus: &mut SnesBus, val: u8) {
        bus.write_u8(u32::from(self.s), val);
        if self.emulation {
            self.s = 0x0100 | ((self.s as u8).wrapping_sub(1) as u16);
        } else {
            self.s = self.s.wrapping_sub(1);
        }
    }

    pub(super) fn pull_u8(&mut self, bus: &mut SnesBus) -> u8 {
        if self.emulation {
            self.s = 0x0100 | ((self.s as u8).wrapping_add(1) as u16);
        } else {
            self.s = self.s.wrapping_add(1);
        }
        bus.read_u8(u32::from(self.s))
    }

    pub(super) fn push_u16(&mut self, bus: &mut SnesBus, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.push_u8(bus, hi);
        self.push_u8(bus, lo);
    }

    pub(super) fn pull_u16(&mut self, bus: &mut SnesBus) -> u16 {
        let lo = self.pull_u8(bus);
        let hi = self.pull_u8(bus);
        u16::from_le_bytes([lo, hi])
    }

    pub(super) fn dp_penalty(&self) -> u32 {
        u32::from((self.d & 0x00FF) != 0)
    }

    pub(super) fn mem_cycles(&self, mode: AddrMode, is_16bit: bool, indexed_penalty: bool) -> u32 {
        let w = u32::from(is_16bit);
        let dp = self.dp_penalty();
        match mode {
            AddrMode::Imm => 2 + w,
            AddrMode::Dp => 3 + w + dp,
            AddrMode::DpX | AddrMode::DpY => 4 + w + dp,
            AddrMode::Abs => 4 + w,
            AddrMode::AbsX | AddrMode::AbsY => 4 + w + u32::from(indexed_penalty),
            AddrMode::Long | AddrMode::LongX => 5 + w,
            AddrMode::DpInd => 5 + w + dp,
            AddrMode::DpIndY => 5 + w + dp + u32::from(indexed_penalty),
            AddrMode::DpIndLong | AddrMode::DpIndLongY => 6 + w + dp,
            AddrMode::SrS => 4 + w,
        }
    }

    pub(super) fn store_cycles(&self, mode: AddrMode, is_16bit: bool) -> u32 {
        let w = u32::from(is_16bit);
        let dp = self.dp_penalty();
        match mode {
            AddrMode::Imm => 2 + w,
            AddrMode::Dp => 3 + w + dp,
            AddrMode::DpX | AddrMode::DpY => 4 + w + dp,
            AddrMode::Abs => 4 + w,
            AddrMode::AbsX | AddrMode::AbsY => 5 + w,
            AddrMode::Long | AddrMode::LongX => 5 + w,
            AddrMode::DpInd => 5 + w + dp,
            AddrMode::DpIndY => 6 + w + dp,
            AddrMode::DpIndLong | AddrMode::DpIndLongY => 6 + w + dp,
            AddrMode::SrS => 4 + w,
        }
    }

    pub(super) fn rmw_cycles(&self, mode: AddrMode, is_16bit: bool) -> u32 {
        let w = 2 * u32::from(is_16bit);
        let dp = self.dp_penalty();
        match mode {
            AddrMode::Dp => 5 + w + dp,
            AddrMode::DpX | AddrMode::DpY => 6 + w + dp,
            AddrMode::Abs => 6 + w,
            AddrMode::AbsX | AddrMode::AbsY => 7 + w,
            _ => 6 + w,
        }
    }

    pub(super) fn push_a(&mut self, bus: &mut SnesBus) -> u32 {
        let m16 = !self.is_8bit_a();
        if m16 {
            self.push_u16(bus, self.a);
        } else {
            self.push_u8(bus, self.a as u8);
        }
        3 + u32::from(m16)
    }

    pub(super) fn pull_a(&mut self, bus: &mut SnesBus) -> u32 {
        let m16 = !self.is_8bit_a();
        if m16 {
            let v = self.pull_u16(bus);
            self.a = v;
            self.update_nz16(v);
        } else {
            let v = self.pull_u8(bus);
            self.a = (self.a & 0xFF00) | u16::from(v);
            self.update_nz8(v);
        }
        4 + u32::from(m16)
    }

    pub(super) fn push_xy(&mut self, bus: &mut SnesBus, reg: u16) -> u32 {
        let x16 = !self.is_8bit_xy();
        if x16 {
            self.push_u16(bus, reg);
        } else {
            self.push_u8(bus, reg as u8);
        }
        3 + u32::from(x16)
    }

    pub(super) fn pull_xy(&mut self, bus: &mut SnesBus) -> u16 {
        if self.is_8bit_xy() {
            let v = self.pull_u8(bus);
            self.update_nz8(v);
            u16::from(v)
        } else {
            let v = self.pull_u16(bus);
            self.update_nz16(v);
            v
        }
    }

    fn wrap_dp_emulation(&self) -> bool {
        self.emulation && (self.d & 0x00FF) == 0
    }

    fn dp_indexed_addr(&self, off: u32, idx: u32) -> u32 {
        if self.wrap_dp_emulation() {
            u32::from(self.d & 0xFF00) | ((off + idx) & 0xFF)
        } else {
            (u32::from(self.d) + off + idx) & 0xFFFF
        }
    }

    fn read_dp_ptr16(&self, bus: &mut SnesBus, dp: u32) -> u32 {
        let lo = u32::from(bus.read_u8(dp));
        let hi_addr = if self.wrap_dp_emulation() {
            (dp & 0xFF00) | ((dp + 1) & 0xFF)
        } else {
            (dp + 1) & 0xFFFF
        };
        let hi = u32::from(bus.read_u8(hi_addr));
        lo | (hi << 8)
    }

    fn resolve_addr(&mut self, bus: &mut SnesBus, mode: AddrMode, width_bytes: u16) -> (u32, bool) {
        let mut indexed_penalty = false;
        let addr = match mode {
            AddrMode::Imm => {
                let addr = (u32::from(self.pbr) << 16) | u32::from(self.pc);
                self.pc = self.pc.wrapping_add(width_bytes);
                addr
            }
            AddrMode::Dp => {
                let off = u32::from(self.fetch_u8(bus));
                (u32::from(self.d) + off) & 0xFFFF
            }
            AddrMode::DpX => {
                let off = u32::from(self.fetch_u8(bus));
                self.dp_indexed_addr(off, u32::from(self.eff_x()))
            }
            AddrMode::DpY => {
                let off = u32::from(self.fetch_u8(bus));
                self.dp_indexed_addr(off, u32::from(self.eff_y()))
            }
            AddrMode::Abs => {
                let off = u32::from(self.fetch_u16(bus));
                (u32::from(self.dbr) << 16) | off
            }
            AddrMode::AbsX => {
                let off = u32::from(self.fetch_u16(bus));
                let sum = off + u32::from(self.eff_x());
                indexed_penalty = !self.is_8bit_xy() || (off & 0xFF00) != (sum & 0xFF00);
                ((u32::from(self.dbr) << 16) + sum) & 0xFF_FFFF
            }
            AddrMode::AbsY => {
                let off = u32::from(self.fetch_u16(bus));
                let sum = off + u32::from(self.eff_y());
                indexed_penalty = !self.is_8bit_xy() || (off & 0xFF00) != (sum & 0xFF00);
                ((u32::from(self.dbr) << 16) + sum) & 0xFF_FFFF
            }
            AddrMode::Long => self.fetch_u24(bus),
            AddrMode::LongX => (self.fetch_u24(bus) + u32::from(self.eff_x())) & 0xFF_FFFF,
            AddrMode::DpInd => {
                let dp = (u32::from(self.d) + u32::from(self.fetch_u8(bus))) & 0xFFFF;
                let ptr = self.read_dp_ptr16(bus, dp);
                (u32::from(self.dbr) << 16) | ptr
            }
            AddrMode::DpIndY => {
                let dp = (u32::from(self.d) + u32::from(self.fetch_u8(bus))) & 0xFFFF;
                let ptr = self.read_dp_ptr16(bus, dp);
                let sum = ptr + u32::from(self.eff_y());
                indexed_penalty = !self.is_8bit_xy() || (ptr & 0xFF00) != (sum & 0xFF00);
                ((u32::from(self.dbr) << 16) + sum) & 0xFF_FFFF
            }
            AddrMode::DpIndLong => {
                let dp = (u32::from(self.d) + u32::from(self.fetch_u8(bus))) & 0xFFFF;
                let lo = u32::from(bus.read_u8(dp));
                let mid = u32::from(bus.read_u8((dp + 1) & 0xFFFF));
                let hi = u32::from(bus.read_u8((dp + 2) & 0xFFFF));
                lo | (mid << 8) | (hi << 16)
            }
            AddrMode::DpIndLongY => {
                let dp = (u32::from(self.d) + u32::from(self.fetch_u8(bus))) & 0xFFFF;
                let lo = u32::from(bus.read_u8(dp));
                let mid = u32::from(bus.read_u8((dp + 1) & 0xFFFF));
                let hi = u32::from(bus.read_u8((dp + 2) & 0xFFFF));
                ((lo | (mid << 8) | (hi << 16)) + u32::from(self.eff_y())) & 0xFF_FFFF
            }
            AddrMode::SrS => {
                let off = u32::from(self.fetch_u8(bus));
                (u32::from(self.s) + off) & 0xFFFF
            }
        };
        (addr, indexed_penalty)
    }

    pub(super) fn update_nz8(&mut self, val: u8) {
        self.set_flag(FLAG_Z, val == 0);
        self.set_flag(FLAG_N, (val & 0x80) != 0);
    }

    pub(super) fn update_nz16(&mut self, val: u16) {
        self.set_flag(FLAG_Z, val == 0);
        self.set_flag(FLAG_N, (val & 0x8000) != 0);
    }

    pub(super) fn transfer_to_xy(&mut self, src: u16, dest_is_x: bool) {
        let masked = if self.is_8bit_xy() {
            let v = src as u8;
            self.update_nz8(v);
            u16::from(v)
        } else {
            self.update_nz16(src);
            src
        };
        if dest_is_x {
            self.x = masked;
        } else {
            self.y = masked;
        }
    }

    pub(super) fn transfer_to_a(&mut self, src: u16) {
        if self.is_8bit_a() {
            let v = src as u8;
            self.a = (self.a & 0xFF00) | u16::from(v);
            self.update_nz8(v);
        } else {
            self.a = src;
            self.update_nz16(src);
        }
    }

    pub(super) fn op_lda(&mut self, bus: &mut SnesBus, mode: AddrMode) -> u32 {
        let m16 = !self.is_8bit_a();
        let (addr, indexed_penalty) = self.resolve_addr(bus, mode, if m16 { 2 } else { 1 });
        if m16 {
            let v = bus.read_u16(addr);
            self.a = v;
            self.update_nz16(v);
        } else {
            let v = bus.read_u8(addr);
            self.a = (self.a & 0xFF00) | u16::from(v);
            self.update_nz8(v);
        }
        self.mem_cycles(mode, m16, indexed_penalty)
    }

    pub(super) fn op_ldxy(&mut self, bus: &mut SnesBus, mode: AddrMode, is_x: bool) -> u32 {
        let x16 = !self.is_8bit_xy();
        let (addr, indexed_penalty) = self.resolve_addr(bus, mode, if x16 { 2 } else { 1 });
        let val = if x16 {
            let v = bus.read_u16(addr);
            self.update_nz16(v);
            v
        } else {
            let v = bus.read_u8(addr);
            self.update_nz8(v);
            u16::from(v)
        };
        if is_x {
            self.x = val;
        } else {
            self.y = val;
        }
        self.mem_cycles(mode, x16, indexed_penalty)
    }

    pub(super) fn op_sta(&mut self, bus: &mut SnesBus, mode: AddrMode) -> u32 {
        let m16 = !self.is_8bit_a();
        let (addr, _) = self.resolve_addr(bus, mode, if m16 { 2 } else { 1 });
        if m16 {
            bus.write_u16(addr, self.a);
        } else {
            bus.write_u8(addr, self.a as u8);
        }
        self.store_cycles(mode, m16)
    }

    pub(super) fn op_stxy(&mut self, bus: &mut SnesBus, mode: AddrMode, reg: u16) -> u32 {
        let x16 = !self.is_8bit_xy();
        let (addr, _) = self.resolve_addr(bus, mode, if x16 { 2 } else { 1 });
        if x16 {
            bus.write_u16(addr, reg);
        } else {
            bus.write_u8(addr, reg as u8);
        }
        self.store_cycles(mode, x16)
    }

    pub(super) fn op_stz(&mut self, bus: &mut SnesBus, mode: AddrMode) -> u32 {
        let m16 = !self.is_8bit_a();
        let (addr, _) = self.resolve_addr(bus, mode, if m16 { 2 } else { 1 });
        if m16 {
            bus.write_u16(addr, 0);
        } else {
            bus.write_u8(addr, 0);
        }
        self.store_cycles(mode, m16)
    }

    pub(super) fn op_adc(&mut self, bus: &mut SnesBus, mode: AddrMode) -> u32 {
        let m16 = !self.is_8bit_a();
        let (addr, indexed_penalty) = self.resolve_addr(bus, mode, if m16 { 2 } else { 1 });
        if m16 {
            let operand = bus.read_u16(addr);
            self.adc16(operand);
        } else {
            let operand = bus.read_u8(addr);
            self.adc8(operand);
        }
        self.mem_cycles(mode, m16, indexed_penalty)
    }

    pub(super) fn op_sbc(&mut self, bus: &mut SnesBus, mode: AddrMode) -> u32 {
        let m16 = !self.is_8bit_a();
        let (addr, indexed_penalty) = self.resolve_addr(bus, mode, if m16 { 2 } else { 1 });
        if m16 {
            let operand = bus.read_u16(addr);
            if (self.p & FLAG_D) != 0 {
                self.sbc_bcd16(operand);
            } else {
                self.adc16(!operand);
            }
        } else {
            let operand = bus.read_u8(addr);
            if (self.p & FLAG_D) != 0 {
                self.sbc_bcd8(operand);
            } else {
                self.adc8(!operand);
            }
        }
        self.mem_cycles(mode, m16, indexed_penalty)
    }

    fn adc8(&mut self, operand: u8) {
        let a = self.a as u8;
        let carry = u16::from((self.p & FLAG_C) != 0);
        if (self.p & FLAG_D) != 0 {
            let mut lo = (a & 0x0F) + (operand & 0x0F) + carry as u8;
            if lo > 9 {
                lo = (lo - 10) | 0x10;
            }
            let mut sum = u16::from(a & 0xF0) + u16::from(operand & 0xF0) + u16::from(lo);
            self.set_flag(FLAG_V, (!(a ^ operand) & (a ^ (sum as u8)) & 0x80) != 0);
            if sum > 0x9F {
                sum += 0x60;
            }
            let res = sum as u8;
            self.set_flag(FLAG_C, sum > 0xFF);
            self.a = (self.a & 0xFF00) | u16::from(res);
            self.update_nz8(res);
            return;
        }
        let sum = u16::from(a) + u16::from(operand) + carry;
        let res = sum as u8;
        self.set_flag(FLAG_C, sum > 0xFF);
        self.set_flag(FLAG_V, (!(a ^ operand) & (a ^ res) & 0x80) != 0);
        self.a = (self.a & 0xFF00) | u16::from(res);
        self.update_nz8(res);
    }

    fn adc16(&mut self, operand: u16) {
        let a = self.a;
        let carry = u32::from((self.p & FLAG_C) != 0);
        if (self.p & FLAG_D) != 0 {
            let mut acc = 0u32;
            let mut c = carry;
            let mut v_flag = false;
            for shift in [0u32, 4, 8, 12] {
                let da = (u32::from(a) >> shift) & 0xF;
                let db = (u32::from(operand) >> shift) & 0xF;
                let mut sum = da + db + c;
                if shift == 12 {
                    let bin = ((u32::from(a) >> 12) + (u32::from(operand) >> 12) + c) & 0xF;
                    v_flag = (((!(u32::from(a) ^ u32::from(operand)))
                        & (u32::from(a) ^ (bin << 12)))
                        & 0x8000)
                        != 0;
                }
                if sum > 9 {
                    sum += 6;
                }
                c = u32::from(sum > 0xF);
                acc |= (sum & 0xF) << shift;
            }
            self.a = acc as u16;
            self.set_flag(FLAG_C, c != 0);
            self.set_flag(FLAG_V, v_flag);
            self.update_nz16(self.a);
            return;
        }
        let sum = u32::from(a) + u32::from(operand) + carry;
        let res = sum as u16;
        self.set_flag(FLAG_C, sum > 0xFFFF);
        self.set_flag(FLAG_V, (!(a ^ operand) & (a ^ res) & 0x8000) != 0);
        self.a = res;
        self.update_nz16(res);
    }

    fn sbc_bcd8(&mut self, operand: u8) {
        let a = self.a as u8;
        let borrow = 1i16 - i16::from((self.p & FLAG_C) != 0);
        let mut lo = i16::from(a & 0x0F) - i16::from(operand & 0x0F) - borrow;
        let mut hi_borrow = 0i16;
        if lo < 0 {
            lo += 10;
            hi_borrow = 1;
        }
        let mut hi = i16::from(a >> 4) - i16::from(operand >> 4) - hi_borrow;
        let underflow = hi < 0;
        if underflow {
            hi += 10;
        }
        let res = (((hi as u8) & 0x0F) << 4) | ((lo as u8) & 0x0F);
        self.set_flag(FLAG_C, !underflow);
        let bin = i32::from(a) - i32::from(operand) - i32::from(borrow);
        self.set_flag(FLAG_V, ((a ^ operand) & (a ^ (bin as u8)) & 0x80) != 0);
        self.a = (self.a & 0xFF00) | u16::from(res);
        self.update_nz8(res);
    }

    fn sbc_bcd16(&mut self, operand: u16) {
        let a = self.a;
        let mut res = 0u16;
        let mut borrow = 1i16 - i16::from((self.p & FLAG_C) != 0);
        let mut v_flag = false;
        for shift in [0u32, 4, 8, 12] {
            let da = ((a >> shift) & 0xF) as i16;
            let db = ((operand >> shift) & 0xF) as i16;
            let mut d = da - db - borrow;
            if shift == 12 {
                let bin_hi = ((d as u16) & 0xF) << 12;
                v_flag = ((a ^ operand) & (a ^ bin_hi) & 0x8000) != 0;
            }
            if d < 0 {
                d += 10;
                borrow = 1;
            } else {
                borrow = 0;
            }
            res |= ((d as u16) & 0xF) << shift;
        }
        self.a = res;
        self.set_flag(FLAG_C, borrow == 0);
        self.set_flag(FLAG_V, v_flag);
        self.update_nz16(res);
    }

    pub(super) fn op_logic<F: FnOnce(u16, u16) -> u16>(
        &mut self,
        bus: &mut SnesBus,
        mode: AddrMode,
        f: F,
    ) -> u32 {
        let m16 = !self.is_8bit_a();
        let (addr, indexed_penalty) = self.resolve_addr(bus, mode, if m16 { 2 } else { 1 });
        if m16 {
            let v = bus.read_u16(addr);
            let res = f(self.a, v);
            self.a = res;
            self.update_nz16(res);
        } else {
            let v = bus.read_u8(addr);
            let res = f(self.a & 0xFF, u16::from(v)) as u8;
            self.a = (self.a & 0xFF00) | u16::from(res);
            self.update_nz8(res);
        }
        self.mem_cycles(mode, m16, indexed_penalty)
    }

    pub(super) fn op_bit_imm(&mut self, bus: &mut SnesBus) -> u32 {
        let m16 = !self.is_8bit_a();
        if m16 {
            let v = self.fetch_u16(bus);
            self.set_flag(FLAG_Z, (self.a & v) == 0);
        } else {
            let v = self.fetch_u8(bus);
            self.set_flag(FLAG_Z, ((self.a as u8) & v) == 0);
        }
        2 + u32::from(m16)
    }

    pub(super) fn op_bit_mem(&mut self, bus: &mut SnesBus, mode: AddrMode) -> u32 {
        let m16 = !self.is_8bit_a();
        let (addr, indexed_penalty) = self.resolve_addr(bus, mode, if m16 { 2 } else { 1 });
        if m16 {
            let v = bus.read_u16(addr);
            self.set_flag(FLAG_N, (v & 0x8000) != 0);
            self.set_flag(FLAG_V, (v & 0x4000) != 0);
            self.set_flag(FLAG_Z, (self.a & v) == 0);
        } else {
            let v = bus.read_u8(addr);
            self.set_flag(FLAG_N, (v & 0x80) != 0);
            self.set_flag(FLAG_V, (v & 0x40) != 0);
            self.set_flag(FLAG_Z, ((self.a as u8) & v) == 0);
        }
        self.mem_cycles(mode, m16, indexed_penalty)
    }

    pub(super) fn op_tsb_trb(&mut self, bus: &mut SnesBus, mode: AddrMode, set_bits: bool) -> u32 {
        let m16 = !self.is_8bit_a();
        let (addr, _) = self.resolve_addr(bus, mode, if m16 { 2 } else { 1 });
        if m16 {
            let m = bus.read_u16(addr);
            self.set_flag(FLAG_Z, (self.a & m) == 0);
            let next = if set_bits { m | self.a } else { m & !self.a };
            bus.write_u16(addr, next);
        } else {
            let m = bus.read_u8(addr);
            let a = self.a as u8;
            self.set_flag(FLAG_Z, (a & m) == 0);
            let next = if set_bits { m | a } else { m & !a };
            bus.write_u8(addr, next);
        }
        self.rmw_cycles(mode, m16)
    }

    pub(super) fn op_cmp_a(&mut self, bus: &mut SnesBus, mode: AddrMode) -> u32 {
        let m16 = !self.is_8bit_a();
        let (addr, indexed_penalty) = self.resolve_addr(bus, mode, if m16 { 2 } else { 1 });
        if m16 {
            let v = bus.read_u16(addr);
            self.cmp16(self.a, v);
        } else {
            let v = bus.read_u8(addr);
            self.cmp8(self.a as u8, v);
        }
        self.mem_cycles(mode, m16, indexed_penalty)
    }

    pub(super) fn op_cmp_xy(&mut self, bus: &mut SnesBus, mode: AddrMode, reg: u16) -> u32 {
        let x16 = !self.is_8bit_xy();
        let (addr, indexed_penalty) = self.resolve_addr(bus, mode, if x16 { 2 } else { 1 });
        if x16 {
            let v = bus.read_u16(addr);
            self.cmp16(reg, v);
        } else {
            let v = bus.read_u8(addr);
            self.cmp8(reg as u8, v);
        }
        self.mem_cycles(mode, x16, indexed_penalty)
    }

    fn cmp8(&mut self, lhs: u8, rhs: u8) {
        let diff = lhs.wrapping_sub(rhs);
        self.set_flag(FLAG_C, lhs >= rhs);
        self.update_nz8(diff);
    }

    fn cmp16(&mut self, lhs: u16, rhs: u16) {
        let diff = lhs.wrapping_sub(rhs);
        self.set_flag(FLAG_C, lhs >= rhs);
        self.update_nz16(diff);
    }

    pub(super) fn op_inc_dec_a(&mut self, delta: i8) -> u32 {
        if self.is_8bit_a() {
            let next = (self.a as u8).wrapping_add_signed(delta);
            self.a = (self.a & 0xFF00) | u16::from(next);
            self.update_nz8(next);
        } else {
            self.a = self.a.wrapping_add_signed(i16::from(delta));
            self.update_nz16(self.a);
        }
        2
    }

    pub(super) fn op_inc_dec_mem(&mut self, bus: &mut SnesBus, mode: AddrMode, delta: i8) -> u32 {
        let m16 = !self.is_8bit_a();
        let (addr, _) = self.resolve_addr(bus, mode, if m16 { 2 } else { 1 });
        if m16 {
            let next = bus.read_u16(addr).wrapping_add_signed(i16::from(delta));
            bus.write_u16(addr, next);
            self.update_nz16(next);
        } else {
            let next = bus.read_u8(addr).wrapping_add_signed(delta);
            bus.write_u8(addr, next);
            self.update_nz8(next);
        }
        self.rmw_cycles(mode, m16)
    }

    pub(super) fn inc_dec_xy(&mut self, reg: u16, delta: i8) -> u16 {
        if self.is_8bit_xy() {
            let next = (reg as u8).wrapping_add_signed(delta);
            self.update_nz8(next);
            u16::from(next)
        } else {
            let next = reg.wrapping_add_signed(i16::from(delta));
            self.update_nz16(next);
            next
        }
    }

    pub(super) fn op_shift_a(&mut self, op: ShiftOp) -> u32 {
        if self.is_8bit_a() {
            let next = self.shift8(self.a as u8, op);
            self.a = (self.a & 0xFF00) | u16::from(next);
        } else {
            self.a = self.shift16(self.a, op);
        }
        2
    }

    pub(super) fn op_shift_mem(&mut self, bus: &mut SnesBus, mode: AddrMode, op: ShiftOp) -> u32 {
        let m16 = !self.is_8bit_a();
        let (addr, _) = self.resolve_addr(bus, mode, if m16 { 2 } else { 1 });
        if m16 {
            let next = self.shift16(bus.read_u16(addr), op);
            bus.write_u16(addr, next);
        } else {
            let next = self.shift8(bus.read_u8(addr), op);
            bus.write_u8(addr, next);
        }
        self.rmw_cycles(mode, m16)
    }

    fn shift8(&mut self, v: u8, op: ShiftOp) -> u8 {
        let old_c = u8::from((self.p & FLAG_C) != 0);
        let (out, c) = match op {
            ShiftOp::Asl => (v << 1, (v & 0x80) != 0),
            ShiftOp::Lsr => (v >> 1, (v & 0x01) != 0),
            ShiftOp::Rol => ((v << 1) | old_c, (v & 0x80) != 0),
            ShiftOp::Ror => ((v >> 1) | (old_c << 7), (v & 0x01) != 0),
        };
        self.set_flag(FLAG_C, c);
        self.update_nz8(out);
        out
    }

    fn shift16(&mut self, v: u16, op: ShiftOp) -> u16 {
        let old_c = u16::from((self.p & FLAG_C) != 0);
        let (out, c) = match op {
            ShiftOp::Asl => (v << 1, (v & 0x8000) != 0),
            ShiftOp::Lsr => (v >> 1, (v & 0x0001) != 0),
            ShiftOp::Rol => ((v << 1) | old_c, (v & 0x8000) != 0),
            ShiftOp::Ror => ((v >> 1) | (old_c << 15), (v & 0x0001) != 0),
        };
        self.set_flag(FLAG_C, c);
        self.update_nz16(out);
        out
    }

    pub(super) fn branch(&mut self, bus: &mut SnesBus, take: bool) -> u32 {
        let off = self.fetch_u8(bus) as i8;
        if take {
            let old_pc = self.pc;
            self.pc = self.pc.wrapping_add_signed(i16::from(off));
            let page_penalty = u32::from(self.emulation && (old_pc & 0xFF00) != (self.pc & 0xFF00));
            3 + page_penalty
        } else {
            2
        }
    }
}
