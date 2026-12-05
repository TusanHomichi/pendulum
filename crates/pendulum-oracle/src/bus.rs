use std::collections::BTreeMap;

use pendulum_importer::RomImage;

/// Total SNES Work RAM size (`$7E0000..=$7FFFFF`, 128 KiB).
pub const WRAM_SIZE: usize = 128 * 1024;
/// Standard SNES Save RAM buffer size (`32 KiB`).
pub const SRAM_SIZE: usize = 32 * 1024;
/// Base 24-bit SNES address of the second WRAM bank (`$7F0000`), used for story flags.
pub const STORY_FLAGS_BASE: u32 = 0x7F_0000;

/// SNES `$4218/$4219` 16-bit auto-joypad button masks.
pub const JOY_B: u16 = 0x8000;
pub const JOY_Y: u16 = 0x4000;
pub const JOY_SELECT: u16 = 0x2000;
pub const JOY_START: u16 = 0x1000;
pub const JOY_UP: u16 = 0x0800;
pub const JOY_DOWN: u16 = 0x0400;
pub const JOY_LEFT: u16 = 0x0200;
pub const JOY_RIGHT: u16 = 0x0100;
pub const JOY_A: u16 = 0x0080;
pub const JOY_X: u16 = 0x0040;
pub const JOY_L: u16 = 0x0020;
pub const JOY_R: u16 = 0x0010;

/// Headless SNES HiROM memory bus, WRAM/SRAM backing stores, and 5A22 math/joypad registers.
#[derive(Debug, Clone)]
pub struct SnesBus {
    rom: Vec<u8>,
    wram: Vec<u8>,
    sram: Vec<u8>,
    pub joypad1: u16,
    joy1_latched: u16,
    nmitimen: u8,
    memsel_fastrom: bool,
    rdnmi_flag: bool,
    in_vblank: bool,
    wmadd: u32,
    wrmpya: u8,
    wrdiv: u16,
    rddiv: u16,
    rdmpy: u16,
    step_bus_accesses: u32,
    step_bus_master_clocks: u64,
}

impl SnesBus {
    /// Creates a new bus mapped to raw HiROM bytes (zeroed 128 KiB WRAM and 32 KiB SRAM).
    pub fn new(rom: Vec<u8>) -> Self {
        Self::with_sram_size(rom, SRAM_SIZE)
    }

    /// Creates a new bus mapped to raw HiROM bytes with explicit SRAM capacity in bytes.
    pub fn with_sram_size(rom: Vec<u8>, sram_size: usize) -> Self {
        Self {
            rom,
            wram: vec![0; WRAM_SIZE],
            sram: vec![0; sram_size],
            joypad1: 0,
            joy1_latched: 0,
            nmitimen: 0,
            memsel_fastrom: false,
            rdnmi_flag: false,
            in_vblank: false,
            wmadd: 0,
            wrmpya: 0xFF,
            wrdiv: 0xFFFF,
            rddiv: 0,
            rdmpy: 0,
            step_bus_accesses: 0,
            step_bus_master_clocks: 0,
        }
    }

    pub fn rom(&self) -> &[u8] {
        &self.rom
    }

    pub fn wram(&self) -> &[u8] {
        &self.wram
    }

    pub fn wram_mut(&mut self) -> &mut [u8] {
        &mut self.wram
    }

    pub fn sram(&self) -> &[u8] {
        &self.sram
    }

    pub fn sram_mut(&mut self) -> &mut [u8] {
        &mut self.sram
    }

    fn sram_index(&self, bank: u8, off: usize) -> Option<usize> {
        if self.sram.is_empty()
            || !(0x6000..0x8000).contains(&off)
            || !matches!(bank & 0x3F, 0x30..=0x3F)
        {
            return None;
        }
        let sram_bank = usize::from(bank & 0x0F);
        let linear_off = (sram_bank << 13) | (off - 0x6000);
        Some(linear_off % self.sram.len())
    }

    pub fn nmi_enabled(&self) -> bool {
        (self.nmitimen & 0x80) != 0
    }

    pub fn auto_joypad_enabled(&self) -> bool {
        (self.nmitimen & 0x01) != 0
    }

    pub fn memsel_fastrom(&self) -> bool {
        self.memsel_fastrom
    }

    /// SNES 5A22 master clocks per bus access based on bank/address region and `$420D` MEMSEL.
    pub fn access_master_clocks(&self, addr24: u32) -> u64 {
        let bank = ((addr24 >> 16) & 0xFF) as u8;
        let off = (addr24 & 0xFFFF) as u16;
        match bank {
            0x40..=0x7F => 8,
            0xC0..=0xFF => {
                if self.memsel_fastrom {
                    6
                } else {
                    8
                }
            }
            0x00..=0x3F | 0x80..=0xBF => match off {
                0x0000..=0x1FFF => 8,
                0x2000..=0x3FFF => 6,
                0x4000..=0x41FF => 12,
                0x4200..=0x5FFF => 6,
                0x6000..=0x7FFF => 8,
                0x8000..=0xFFFF => {
                    if bank >= 0x80 && self.memsel_fastrom {
                        6
                    } else {
                        8
                    }
                }
            },
        }
    }

    pub(crate) fn begin_cpu_step(&mut self) {
        self.step_bus_accesses = 0;
        self.step_bus_master_clocks = 0;
    }

    pub(crate) fn take_cpu_step_clocks(&mut self) -> (u32, u64) {
        let out = (self.step_bus_accesses, self.step_bus_master_clocks);
        self.step_bus_accesses = 0;
        self.step_bus_master_clocks = 0;
        out
    }

    fn record_bus_access(&mut self, addr24: u32) {
        self.step_bus_accesses = self.step_bus_accesses.saturating_add(1);
        self.step_bus_master_clocks += self.access_master_clocks(addr24);
    }

    pub fn set_vblank(&mut self, active: bool) {
        self.in_vblank = active;
        if active {
            self.rdnmi_flag = true;
            if self.auto_joypad_enabled() {
                self.joy1_latched = self.joypad1;
            }
        }
    }

    pub fn read_wram_u8(&self, offset: usize) -> u8 {
        self.wram.get(offset % WRAM_SIZE).copied().unwrap_or(0)
    }

    pub fn write_wram_u8(&mut self, offset: usize, val: u8) {
        if let Some(cell) = self.wram.get_mut(offset % WRAM_SIZE) {
            *cell = val;
        }
    }

    pub fn read_wram_u16(&self, offset: usize) -> u16 {
        u16::from_le_bytes([self.read_wram_u8(offset), self.read_wram_u8(offset + 1)])
    }

    pub fn write_wram_u16(&mut self, offset: usize, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.write_wram_u8(offset, lo);
        self.write_wram_u8(offset + 1, hi);
    }

    pub fn read_u8(&mut self, addr24: u32) -> u8 {
        let addr24 = addr24 & 0xFF_FFFF;
        self.record_bus_access(addr24);
        let bank = ((addr24 >> 16) & 0xFF) as u8;
        let off = (addr24 & 0xFFFF) as usize;

        match bank {
            0x7E | 0x7F => {
                let wram_off = ((usize::from(bank - 0x7E)) << 16) | off;
                self.wram[wram_off]
            }
            0x00..=0x3F | 0x80..=0xBF => {
                if off < 0x2000 {
                    self.wram[off]
                } else if (0x2000..0x6000).contains(&off) {
                    self.read_hw_register(off as u16)
                } else if let Some(sram_idx) = self.sram_index(bank, off) {
                    self.sram[sram_idx]
                } else if off >= 0x8000 {
                    self.read_rom_snes(addr24)
                } else {
                    0
                }
            }
            0x40..=0x7D | 0xC0..=0xFF => self.read_rom_snes(addr24),
        }
    }

    pub fn peek_u8(&self, addr24: u32) -> u8 {
        let addr24 = addr24 & 0xFF_FFFF;
        let bank = ((addr24 >> 16) & 0xFF) as u8;
        let off = (addr24 & 0xFFFF) as usize;

        match bank {
            0x7E | 0x7F => self.wram[((usize::from(bank - 0x7E)) << 16) | off],
            0x00..=0x3F | 0x80..=0xBF => {
                if off < 0x2000 {
                    self.wram[off]
                } else if let Some(sram_idx) = self.sram_index(bank, off) {
                    self.sram[sram_idx]
                } else if off >= 0x8000 {
                    self.read_rom_snes(addr24)
                } else {
                    0
                }
            }
            0x40..=0x7D | 0xC0..=0xFF => self.read_rom_snes(addr24),
        }
    }

    pub fn write_u8(&mut self, addr24: u32, val: u8) {
        let addr24 = addr24 & 0xFF_FFFF;
        self.record_bus_access(addr24);
        let bank = ((addr24 >> 16) & 0xFF) as u8;
        let off = (addr24 & 0xFFFF) as usize;

        match bank {
            0x7E | 0x7F => {
                let wram_off = ((usize::from(bank - 0x7E)) << 16) | off;
                self.wram[wram_off] = val;
            }
            0x00..=0x3F | 0x80..=0xBF => {
                if off < 0x2000 {
                    self.wram[off] = val;
                } else if (0x2000..0x6000).contains(&off) {
                    self.write_hw_register(off as u16, val);
                } else if let Some(sram_idx) = self.sram_index(bank, off) {
                    self.sram[sram_idx] = val;
                }
            }
            0x40..=0x7D | 0xC0..=0xFF => {}
        }
    }

    pub fn read_u16(&mut self, addr24: u32) -> u16 {
        let lo = self.read_u8(addr24);
        let hi = self.read_u8((addr24 + 1) & 0xFF_FFFF);
        u16::from_le_bytes([lo, hi])
    }

    pub fn peek_u16(&self, addr24: u32) -> u16 {
        let lo = self.peek_u8(addr24);
        let hi = self.peek_u8((addr24 + 1) & 0xFF_FFFF);
        u16::from_le_bytes([lo, hi])
    }

    pub fn write_u16(&mut self, addr24: u32, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.write_u8(addr24, lo);
        self.write_u8((addr24 + 1) & 0xFF_FFFF, hi);
    }

    /// Reads one flag bit at a 24-bit SNES address without mutating hardware registers.
    pub fn read_flag_at(&self, snes_addr: u32, bit: u8) -> bool {
        if bit >= 8 {
            return false;
        }
        (self.peek_u8(snes_addr) & (1u8 << bit)) != 0
    }

    /// Parses importer story flag names formatted as `rom_7fXXXX_bN` into `(offset_in_7f, bit)`.
    pub fn parse_rom_flag_name(name: &str) -> Option<(u16, u8)> {
        let rest = name.strip_prefix("rom_7f")?;
        let (hex_off, bit_str) = rest.split_once("_b")?;
        if hex_off.len() != 4 {
            return None;
        }
        let off = u16::from_str_radix(hex_off, 16).ok()?;
        let bit = bit_str.parse::<u8>().ok()?;
        (bit < 8).then_some((off, bit))
    }

    pub fn read_story_flag(&self, offset_in_7f: u16, bit: u8) -> bool {
        self.read_flag_at(STORY_FLAGS_BASE + u32::from(offset_in_7f), bit)
    }

    pub fn read_named_story_flag(&self, name: &str) -> Option<bool> {
        let (off, bit) = Self::parse_rom_flag_name(name)?;
        Some(self.read_story_flag(off, bit))
    }

    /// Returns every set story-flag bit in `$7F0000..$7F0000 + byte_len` using `rom_7fXXXX_bN` keys.
    pub fn dump_nonzero_story_flags(&self, byte_len: u16) -> BTreeMap<String, bool> {
        let mut flags = BTreeMap::new();
        for off in 0..byte_len {
            let byte = self.wram[0x1_0000 + usize::from(off)];
            if byte == 0 {
                continue;
            }
            for bit in 0u8..8 {
                if (byte & (1 << bit)) != 0 {
                    flags.insert(format!("rom_7f{off:04x}_b{bit}"), true);
                }
            }
        }
        flags
    }

    fn read_rom_snes(&self, addr24: u32) -> u8 {
        RomImage::snes_to_file_offset(addr24)
            .and_then(|off| self.rom.get(off).copied())
            .unwrap_or(0)
    }

    fn read_hw_register(&mut self, reg: u16) -> u8 {
        match reg {
            0x2180 => {
                let idx = (self.wmadd as usize) % WRAM_SIZE;
                self.wmadd = (self.wmadd + 1) & 0x1_FFFF;
                self.wram[idx]
            }
            0x4210 => {
                let out = 0x02 | if self.rdnmi_flag { 0x80 } else { 0x00 };
                self.rdnmi_flag = false;
                out
            }
            0x4212 => {
                if self.in_vblank {
                    0x80
                } else {
                    0x00
                }
            }
            0x4214 => self.rddiv as u8,
            0x4215 => (self.rddiv >> 8) as u8,
            0x4216 => self.rdmpy as u8,
            0x4217 => (self.rdmpy >> 8) as u8,
            0x4218 => self.joy1_latched as u8,
            0x4219 => (self.joy1_latched >> 8) as u8,
            _ => 0,
        }
    }

    fn write_hw_register(&mut self, reg: u16, val: u8) {
        match reg {
            0x2180 => {
                let idx = (self.wmadd as usize) % WRAM_SIZE;
                self.wram[idx] = val;
                self.wmadd = (self.wmadd + 1) & 0x1_FFFF;
            }
            0x2181 => self.wmadd = (self.wmadd & 0x1_FF00) | u32::from(val),
            0x2182 => self.wmadd = (self.wmadd & 0x1_00FF) | (u32::from(val) << 8),
            0x2183 => self.wmadd = (self.wmadd & 0x0_FFFF) | ((u32::from(val) & 1) << 16),
            0x4200 => self.nmitimen = val,
            0x4202 => self.wrmpya = val,
            0x4203 => {
                self.rdmpy = u16::from(self.wrmpya) * u16::from(val);
            }
            0x4204 => self.wrdiv = (self.wrdiv & 0xFF00) | u16::from(val),
            0x4205 => self.wrdiv = (self.wrdiv & 0x00FF) | (u16::from(val) << 8),
            0x4206 => {
                if val == 0 {
                    self.rddiv = 0xFFFF;
                    self.rdmpy = self.wrdiv;
                } else {
                    let divisor = u16::from(val);
                    self.rddiv = self.wrdiv / divisor;
                    self.rdmpy = self.wrdiv % divisor;
                }
            }
            0x420D => self.memsel_fastrom = (val & 0x01) != 0,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hirom_mirroring_wram_port_math_and_story_flags_work() {
        let mut rom = vec![0u8; 0x1_0000];
        rom[0x9234] = 0xAB;
        let mut bus = SnesBus::new(rom);

        // HiROM bank $C0 and bank $00 ($8000..$FFFF) alias the same ROM byte.
        assert_eq!(bus.read_u8(0xC0_9234), 0xAB);
        assert_eq!(bus.read_u8(0x00_9234), 0xAB);
        assert_eq!(bus.read_u8(0x80_9234), 0xAB);

        // Bank $00 $0000..$1FFF mirrors $7E0000..$7E1FFF.
        bus.write_u8(0x00_0420, 0x5A);
        assert_eq!(bus.read_u8(0x7E_0420), 0x5A);

        // WRAM port $2180..$2183 streams into bank $7F.
        bus.write_u8(0x00_2181, 0x10);
        bus.write_u8(0x00_2182, 0x00);
        bus.write_u8(0x00_2183, 0x01); // $7F0010
        bus.write_u8(0x00_2180, 0b0000_0101);
        assert_eq!(bus.read_named_story_flag("rom_7f0010_b0"), Some(true));
        assert_eq!(bus.read_named_story_flag("rom_7f0010_b1"), Some(false));
        assert_eq!(bus.read_named_story_flag("rom_7f0010_b2"), Some(true));
        assert_eq!(bus.read_named_story_flag("invalid"), None);
        assert_eq!(
            bus.dump_nonzero_story_flags(0x20),
            BTreeMap::from([
                ("rom_7f0010_b0".to_string(), true),
                ("rom_7f0010_b2".to_string(), true),
            ])
        );

        // Hardware multiplier & divider (including divide-by-zero behavior).
        bus.write_u8(0x00_4202, 17);
        bus.write_u8(0x00_4203, 3);
        assert_eq!(bus.read_u16(0x00_4216), 51);

        bus.write_u16(0x00_4204, 100);
        bus.write_u8(0x00_4206, 7);
        assert_eq!(bus.read_u16(0x00_4214), 14);
        assert_eq!(bus.read_u16(0x00_4216), 2);

        bus.write_u16(0x00_4204, 77);
        bus.write_u8(0x00_4206, 0);
        assert_eq!(bus.read_u16(0x00_4214), 0xFFFF);
        assert_eq!(bus.read_u16(0x00_4216), 77);
    }

    #[test]
    fn auto_joypad_latches_4218_only_when_nmitimen_bit_0_is_enabled() {
        let mut bus = SnesBus::new(vec![0u8; 0x1_0000]);
        bus.joypad1 = JOY_RIGHT | JOY_A;

        // $4200 = $80 (NMI enabled, auto-joypad disabled): $4218 must remain 0 across VBlank.
        bus.write_u8(0x00_4200, 0x80);
        bus.set_vblank(true);
        assert_eq!(bus.read_u16(0x00_4218), 0);

        // $4200 = $81 (NMI + auto-joypad enabled): VBlank latches joypad1 into $4218/$4219.
        bus.write_u8(0x00_4200, 0x81);
        bus.set_vblank(true);
        assert_eq!(bus.read_u16(0x00_4218), JOY_RIGHT | JOY_A);

        // Disabling bit 0 preserves previously latched $4218 even if raw joypad1 changes.
        bus.joypad1 = JOY_LEFT;
        bus.write_u8(0x00_4200, 0x80);
        bus.set_vblank(true);
        assert_eq!(bus.read_u16(0x00_4218), JOY_RIGHT | JOY_A);
    }

    #[test]
    fn hirom_sram_indexes_by_bank_bits_and_mirrors_configured_size() {
        let mut bus = SnesBus::new(vec![0u8; 0x1_0000]);
        bus.write_u8(0x30_6000, 0x11);
        bus.write_u8(0x31_6000, 0x22);
        bus.write_u8(0x32_6000, 0x33);
        bus.write_u8(0x33_6000, 0x44);
        bus.write_u8(0x33_7FFF, 0x55);

        assert_eq!(bus.peek_u8(0x30_6000), 0x11);
        assert_eq!(bus.read_u8(0x30_6000), 0x11);
        assert_eq!(bus.peek_u8(0x31_6000), 0x22);
        assert_eq!(bus.read_u8(0x31_6000), 0x22);
        assert_eq!(bus.peek_u8(0x32_6000), 0x33);
        assert_eq!(bus.read_u8(0x32_6000), 0x33);
        assert_eq!(bus.peek_u8(0x33_6000), 0x44);
        assert_eq!(bus.read_u8(0x33_6000), 0x44);
        assert_eq!(bus.peek_u8(0x33_7FFF), 0x55);
        assert_eq!(bus.read_u8(0x33_7FFF), 0x55);

        assert_eq!(bus.sram()[0x0000], 0x11);
        assert_eq!(bus.sram()[0x2000], 0x22);
        assert_eq!(bus.sram()[0x4000], 0x33);
        assert_eq!(bus.sram()[0x6000], 0x44);
        assert_eq!(bus.sram()[0x7FFF], 0x55);

        assert_eq!(bus.read_u8(0xB0_6000), 0x11);
        assert_eq!(bus.read_u8(0xB1_6000), 0x22);
        assert_eq!(bus.read_u8(0xB2_6000), 0x33);
        assert_eq!(bus.read_u8(0xB3_6000), 0x44);
        assert_eq!(bus.read_u8(0x34_6000), 0x11);
        assert_eq!(bus.read_u8(0x35_6000), 0x22);
        assert_eq!(bus.read_u8(0x3F_6000), 0x44);
        assert_eq!(bus.read_u8(0xB4_6000), 0x11);
        assert_eq!(bus.read_u8(0xBF_6000), 0x44);

        // Writes via mirrored bank $B2 update bank $32 (offset 0x4000) without touching $30.
        bus.write_u8(0xB2_6000, 0x99);
        assert_eq!(bus.read_u8(0x32_6000), 0x99);
        assert_eq!(bus.read_u8(0x36_6000), 0x99);
        assert_eq!(bus.read_u8(0x30_6000), 0x11);

        // Unmapped $6000-$7FFF banks must not alias SRAM.
        bus.write_u8(0x2F_6000, 0xAA);
        assert_eq!(bus.read_u8(0x2F_6000), 0);
        assert_eq!(bus.peek_u8(0x2F_6000), 0);
        assert_eq!(bus.read_u8(0x00_6000), 0);
        assert_eq!(bus.read_u8(0x3F_6000), 0x44);

        // 8 KiB SRAM wraps across every SRAM bank ($30..=$3F, $B0..=$BF).
        let mut sram_8k = SnesBus::with_sram_size(vec![0u8; 0x1_0000], 8 * 1024);
        sram_8k.write_u8(0x30_6123, 0x7A);
        assert_eq!(sram_8k.read_u8(0x31_6123), 0x7A);
        assert_eq!(sram_8k.read_u8(0xB0_6123), 0x7A);
        sram_8k.sram_mut()[0x0123] = 0x5C;
        assert_eq!(sram_8k.peek_u8(0xB3_6123), 0x5C);

        // 0-byte SRAM ignores writes and reads 0 without panicking.
        let mut sram_none = SnesBus::with_sram_size(vec![0u8; 0x1_0000], 0);
        sram_none.write_u8(0x30_6000, 0xDE);
        assert_eq!(sram_none.read_u8(0x30_6000), 0);
        assert_eq!(sram_none.peek_u8(0x30_6000), 0);
    }
}
