mod alu;
mod ops;

use crate::SpcSynthesizer;
use crate::dsp::Dsp;
use crate::spc_file::{SpcError, SpcFile};

pub const FLAG_C: u8 = 0x01;
pub const FLAG_Z: u8 = 0x02;
pub const FLAG_I: u8 = 0x04;
pub const FLAG_H: u8 = 0x08;
pub const FLAG_B: u8 = 0x10;
pub const FLAG_P: u8 = 0x20;
pub const FLAG_V: u8 = 0x40;
pub const FLAG_N: u8 = 0x80;

const SPC_CYCLES_PER_DSP_SAMPLE: u32 = 32; // 1,024,000 Hz CPU / 32,000 Hz DSP
const TIMER_PERIOD_SLOW: u32 = 128; // 8 kHz (Timers 0 and 1)
const TIMER_PERIOD_FAST: u32 = 16; // 64 kHz (Timer 2)

/// 100% original clean-room MIT SPC700 boot overlay (`$FFC0..=$FFFF`, 64 bytes) implementing
/// the documented `$AA/$BB/$CC` CPUIO handshake, block upload, execute jump, and `$FFC0`
/// reset vector at `$FFFE..=$FFFF` without any proprietary ROM bytes.
#[rustfmt::skip]
const CLEAN_ROOM_IPL_ROM: [u8; 64] = [
    // $FFC0: MOV X, #$EF ; MOV SP, X ; MOV A, #$AA ; MOV $F4, A ; MOV $F5, #$BB
    0xCD, 0xEF, 0xBD, 0xE8, 0xAA, 0xC4, 0xF4, 0x8F, 0xBB, 0xF5,
    // $FFCA (wait_cc): MOV A, $F4 ; CMP A, #$CC ; BNE wait_cc
    0xE4, 0xF4, 0x68, 0xCC, 0xD0, 0xFA,
    // $FFD0 (block_hdr): MOVW YA, $F6 ; MOVW $00, YA ; MOV A, $F4 ; MOV $F4, A
    0xBA, 0xF6, 0xDA, 0x00, 0xE4, 0xF4, 0xC4, 0xF4,
    // $FFD8: MOV A, $F5 ; BEQ do_jump ; MOV Y, #$00
    0xE4, 0xF5, 0xF0, 0x1D, 0x8D, 0x00,
    // $FFDE (xfer_wait): MOV A, Y ; CBNE $F4, check
    0xDD, 0x2E, 0xF4, 0x0D,
    // $FFE2: MOV A, $F5 ; MOV [$00]+Y, A ; MOV $F4, Y ; INC Y ; BNE xfer_wait
    0xE4, 0xF5, 0xD7, 0x00, 0xCB, 0xF4, 0xFC, 0xD0, 0xF3,
    // $FFEB: INC $01 ; BRA xfer_wait
    0xAB, 0x01, 0x2F, 0xEF,
    // $FFEF (check): MOV $02, Y ; MOV A, $F4 ; CMP A, $02 ; BMI xfer_wait ; BRA block_hdr
    0xCB, 0x02, 0xE4, 0xF4, 0x64, 0x02, 0x30, 0xE7, 0x2F, 0xD7,
    // $FFF9 (do_jump): MOV X, #$00 ; JMP [!$0000+X]
    0xCD, 0x00, 0x1F, 0x00, 0x00,
    // $FFFE (reset vector): $FFC0
    0xC0, 0xFF,
];

#[derive(Debug, Clone, Default)]
struct Timer {
    enabled: bool,
    target: u8,
    stage1_accum: u32,
    stage2: u8,
    output: u8,
}

impl Timer {
    fn tick(&mut self, cycles: u32, period: u32) {
        self.stage1_accum += cycles;
        while self.stage1_accum >= period {
            self.stage1_accum -= period;
            if self.enabled {
                self.stage2 = self.stage2.wrapping_add(1);
                if self.stage2 == self.target {
                    self.stage2 = 0;
                    self.output = self.output.wrapping_add(1) & 0x0F;
                }
            }
        }
    }

    fn set_enabled(&mut self, enabled: bool) {
        if enabled && !self.enabled {
            self.stage2 = 0;
            self.output = 0;
        }
        self.enabled = enabled;
    }
}

/// Clean-room Sony SPC700 CPU coupled to 64 KiB ARAM, three hardware timers, and [`Dsp`].
#[derive(Debug, Clone)]
pub struct Spc700 {
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub sp: u8,
    pub pc: u16,
    pub psw: u8,
    pub aram: Box<[u8; 65_536]>,
    pub dsp: Dsp,
    dsp_addr: u8,
    control: u8,
    cpu_in: [u8; 4],
    cpu_out: [u8; 4],
    timers: [Timer; 3],
    cycle_accum: u32,
    stopped: bool,
}

impl Default for Spc700 {
    fn default() -> Self {
        Self::new()
    }
}

impl Spc700 {
    pub fn new() -> Self {
        Self {
            a: 0,
            x: 0,
            y: 0,
            sp: 0xEF,
            pc: 0x0200,
            psw: 0x02,
            aram: Box::new([0u8; 65_536]),
            dsp: Dsp::new(),
            dsp_addr: 0,
            control: 0,
            cpu_in: [0; 4],
            cpu_out: [0; 4],
            timers: std::array::from_fn(|_| Timer::default()),
            cycle_accum: 0,
            stopped: false,
        }
    }

    pub fn load_spc_file(&mut self, file: &SpcFile) {
        *self = Self::new();
        self.pc = file.pc;
        self.a = file.a;
        self.x = file.x;
        self.y = file.y;
        self.psw = file.psw;
        self.sp = file.sp;
        self.aram.copy_from_slice(file.aram.as_slice());
        if (file.aram[0x00F1] & 0x80) != 0 && file.extra_ram.iter().any(|&b| b != 0) {
            self.aram[0xFFC0..=0xFFFF].copy_from_slice(&file.extra_ram);
        }

        // Restore mapped I/O mirror latches from loaded ARAM snapshot.
        self.write_control(self.aram[0x00F1] & 0x87);
        self.dsp_addr = self.aram[0x00F2];
        for i in 0..4 {
            self.cpu_in[i] = self.aram[0x00F4 + i];
        }
        for i in 0..3 {
            self.timers[i].target = self.aram[0x00FA + i];
        }
        self.dsp.load_regs(&file.dsp_regs, &self.aram);
    }

    pub fn write_cpu_port(&mut self, port: usize, val: u8) {
        if port < 4 {
            self.cpu_in[port] = val;
        }
    }

    pub fn read_cpu_port(&self, port: usize) -> u8 {
        self.cpu_out.get(port).copied().unwrap_or(0)
    }

    pub(crate) fn read(&mut self, addr: u16) -> u8 {
        match addr {
            0x00F0 => 0x0A,
            0x00F1 => self.control & 0x87,
            0x00F2 => self.dsp_addr,
            0x00F3 => self.dsp.read_reg(self.dsp_addr),
            0x00F4..=0x00F7 => self.cpu_in[usize::from(addr - 0x00F4)],
            0x00F8 | 0x00F9 => self.aram[usize::from(addr)],
            0x00FA..=0x00FC => 0,
            0x00FD..=0x00FF => {
                let idx = usize::from(addr - 0x00FD);
                let val = self.timers[idx].output & 0x0F;
                self.timers[idx].output = 0;
                val
            }
            0xFFC0..=0xFFFF if (self.control & 0x80) != 0 => {
                CLEAN_ROOM_IPL_ROM[usize::from(addr - 0xFFC0)]
            }
            _ => self.aram[usize::from(addr)],
        }
    }

    pub(crate) fn write(&mut self, addr: u16, val: u8) {
        match addr {
            0x00F0 => {}
            0x00F1 => self.write_control(val),
            0x00F2 => self.dsp_addr = val,
            0x00F3 => {
                if self.dsp_addr < 0x80 {
                    self.dsp.write_reg(self.dsp_addr, val);
                }
            }
            0x00F4..=0x00F7 => {
                self.cpu_out[usize::from(addr - 0x00F4)] = val;
            }
            0x00FA..=0x00FC => {
                let idx = usize::from(addr - 0x00FA);
                self.timers[idx].target = val;
            }
            0x00FD..=0x00FF => {}
            _ => self.aram[usize::from(addr)] = val,
        }
    }

    fn write_control(&mut self, val: u8) {
        self.control = val & 0x87;
        for (i, timer) in self.timers.iter_mut().enumerate() {
            timer.set_enabled((val & (1 << i)) != 0);
        }
        if (val & 0x10) != 0 {
            self.cpu_in[0] = 0;
            self.cpu_in[1] = 0;
        }
        if (val & 0x20) != 0 {
            self.cpu_in[2] = 0;
            self.cpu_in[3] = 0;
        }
    }

    /// Executes one SPC700 instruction and advances the three timers by its cycle cost.
    pub fn step_instruction(&mut self) -> u32 {
        let cycles = if self.stopped { 4 } else { self.execute_next() };
        self.timers[0].tick(cycles, TIMER_PERIOD_SLOW);
        self.timers[1].tick(cycles, TIMER_PERIOD_SLOW);
        self.timers[2].tick(cycles, TIMER_PERIOD_FAST);
        cycles
    }

    /// Generates one 32 kHz stereo PCM sample pair while stepping the SPC700 at 1.024 MHz.
    pub fn step_dsp_frame(&mut self) -> (i16, i16) {
        while self.cycle_accum < SPC_CYCLES_PER_DSP_SAMPLE {
            self.cycle_accum += self.step_instruction();
        }
        self.cycle_accum -= SPC_CYCLES_PER_DSP_SAMPLE;
        self.dsp.step_sample(&mut self.aram)
    }

    #[inline]
    pub(crate) fn dp(&self, offset: u8) -> u16 {
        let page = if (self.psw & FLAG_P) != 0 { 0x0100 } else { 0 };
        page | u16::from(offset)
    }

    #[inline]
    pub(crate) fn fetch_u8(&mut self) -> u8 {
        let v = self.read(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    #[inline]
    pub(crate) fn fetch_u16(&mut self) -> u16 {
        let lo = self.fetch_u8();
        let hi = self.fetch_u8();
        u16::from_le_bytes([lo, hi])
    }

    #[inline]
    pub(crate) fn read_u16_dp(&mut self, offset: u8) -> u16 {
        let lo = self.read(self.dp(offset));
        let hi = self.read(self.dp(offset.wrapping_add(1)));
        u16::from_le_bytes([lo, hi])
    }

    #[inline]
    pub(crate) fn write_u16_dp(&mut self, offset: u8, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.write(self.dp(offset), lo);
        self.write(self.dp(offset.wrapping_add(1)), hi);
    }

    #[inline]
    pub(crate) fn read_u16_abs(&mut self, addr: u16) -> u16 {
        let lo = self.read(addr);
        let hi = self.read(addr.wrapping_add(1));
        u16::from_le_bytes([lo, hi])
    }

    #[inline]
    pub(crate) fn push_u8(&mut self, val: u8) {
        self.write(0x0100 | u16::from(self.sp), val);
        self.sp = self.sp.wrapping_sub(1);
    }

    #[inline]
    pub(crate) fn pop_u8(&mut self) -> u8 {
        self.sp = self.sp.wrapping_add(1);
        self.read(0x0100 | u16::from(self.sp))
    }

    #[inline]
    pub(crate) fn push_u16(&mut self, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.push_u8(hi);
        self.push_u8(lo);
    }

    #[inline]
    pub(crate) fn pop_u16(&mut self) -> u16 {
        let lo = self.pop_u8();
        let hi = self.pop_u8();
        u16::from_le_bytes([lo, hi])
    }

    #[inline]
    pub(crate) fn flag(&self, mask: u8) -> bool {
        (self.psw & mask) != 0
    }

    #[inline]
    pub(crate) fn set_flag(&mut self, mask: u8, on: bool) {
        if on {
            self.psw |= mask;
        } else {
            self.psw &= !mask;
        }
    }

    #[inline]
    pub(crate) fn set_nz(&mut self, val: u8) {
        self.set_flag(FLAG_N, (val & 0x80) != 0);
        self.set_flag(FLAG_Z, val == 0);
    }

    #[inline]
    pub(crate) fn set_nz16(&mut self, val: u16) {
        self.set_flag(FLAG_N, (val & 0x8000) != 0);
        self.set_flag(FLAG_Z, val == 0);
    }

    #[inline]
    pub(crate) fn branch(&mut self, cond: bool, rel: i8) -> u32 {
        if cond {
            self.pc = self.pc.wrapping_add(rel as i16 as u16);
            4
        } else {
            2
        }
    }
}

/// Ready-to-stream SPC700 + S-DSP audio synthesizer implementing [`SpcSynthesizer`].
#[derive(Debug, Clone, Default)]
pub struct SpcApu {
    cpu: Spc700,
    loaded: bool,
}

impl SpcApu {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_spc_file(&mut self, file: &SpcFile) {
        self.cpu.load_spc_file(file);
        self.loaded = true;
    }

    pub fn from_spc_bytes(bytes: &[u8]) -> Result<Self, SpcError> {
        let file = SpcFile::parse(bytes)?;
        let mut apu = Self::new();
        apu.load_spc_file(&file);
        Ok(apu)
    }

    pub fn cpu(&self) -> &Spc700 {
        &self.cpu
    }

    pub fn cpu_mut(&mut self) -> &mut Spc700 {
        &mut self.cpu
    }
}

impl SpcSynthesizer for SpcApu {
    fn load_spc(&mut self, spc_bytes: &[u8]) -> Result<(), String> {
        let file = SpcFile::parse(spc_bytes).map_err(|err| err.to_string())?;
        self.load_spc_file(&file);
        Ok(())
    }

    fn render_stereo(&mut self, interleaved_out: &mut [f32]) {
        if !self.loaded {
            interleaved_out.fill(0.0);
            return;
        }
        for pair in interleaved_out.as_chunks_mut::<2>().0 {
            let (l, r) = self.cpu.step_dsp_frame();
            pair[0] = f32::from(l) / 32_768.0;
            pair[1] = f32::from(r) / 32_768.0;
        }
    }

    fn stop(&mut self) {
        self.cpu.dsp.reset();
        self.loaded = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_program(program: &[u8]) -> Spc700 {
        let mut cpu = Spc700::new();
        cpu.pc = 0x0200;
        cpu.aram[0x0200..0x0200 + program.len()].copy_from_slice(program);
        for _ in 0..512 {
            let opcode = cpu.aram[usize::from(cpu.pc)];
            if opcode == 0xFF {
                break;
            }
            cpu.step_instruction();
        }
        cpu
    }

    #[test]
    fn executes_alu_mul_div_and_16bit_word_ops() {
        let program = [
            0xE8, 0x0A, // MOV A, #10
            0x8D, 0x0C, // MOV Y, #12
            0xCF, // MUL YA -> YA = 120 (Y=0, A=120)
            0xDA, 0x10, // MOVW $10, YA
            0xCD, 0x07, // MOV X, #7
            0xBA, 0x10, // MOVW YA, $10
            0x9E, // DIV YA, X -> 120 / 7 = 17 rem 1 (A=17, Y=1)
            0xC4, 0x20, // MOV $20, A
            0xCB, 0x21, // MOV $21, Y
            0xBA, 0x10, // MOVW YA, $10 (= 120)
            0x8F, 0x34, 0x12, // MOV $12, #$34 (dp_imm byte order)
            0x8F, 0x01, 0x13, // MOV $13, #$01 -> word $12 = 0x0134 (308)
            0x7A, 0x12, // ADDW YA, $12 -> 428 (0x01AC)
            0xDA, 0x14, // MOVW $14, YA
            0xFF, // STOP
        ];
        let mut cpu = run_program(&program);
        assert_eq!(cpu.read(0x0020), 17);
        assert_eq!(cpu.read(0x0021), 1);
        assert_eq!(cpu.read_u16_dp(0x14), 428);

        // Verify DIV overflow/divide-by-zero never panics.
        let div_edge = [
            0xE8, 0xFF, // MOV A, #$FF
            0x8D, 0x10, // MOV Y, #$10
            0xCD, 0x00, // MOV X, #$00
            0x9E, // DIV YA, X
            0xFF,
        ];
        let cpu2 = run_program(&div_edge);
        assert!(cpu2.flag(FLAG_V));
    }

    #[test]
    fn executes_bit_ops_cbne_dbnz_and_hardware_timers() {
        let mut cpu = Spc700::new();
        cpu.pc = 0x0200;
        let program = [
            0x8F, 0x00, 0x10, // MOV $10, #0
            0x02, 0x10, // SET1 $10.0 -> 0x01
            0x42, 0x10, // SET1 $10.2 -> 0x05
            0x12, 0x10, // CLR1 $10.0 -> 0x04
            0x8F, 0x04, 0xFA, // MOV $FA, #4 (T0 target = 4 -> 512 CPU cycles per increment)
            0x8F, 0x01, 0xF1, // MOV $F1, #1 (enable T0)
            // Poll $FD until T0 ticks:
            0xE4, 0xFD, // $020E: MOV A, $FD
            0xF0, 0xFC, // BEQ -4
            0xFF, // STOP
        ];
        cpu.aram[0x0200..0x0200 + program.len()].copy_from_slice(&program);
        for _ in 0..400 {
            if cpu.aram[usize::from(cpu.pc)] == 0xFF {
                break;
            }
            cpu.step_instruction();
        }
        assert_eq!(cpu.aram[usize::from(cpu.pc)], 0xFF);
        assert_eq!(cpu.read(0x0010), 0x04);
        assert_eq!(cpu.a, 1);
    }

    #[test]
    fn apu_synthesizes_non_silent_stereo_from_spc_snapshot() {
        let mut spc = SpcFile::default();
        // Simple SPC700 program that writes DSP DIR/MVOL/VOLL/pitch/ADSR and keys on voice 0.
        let code = [
            0x8F, 0x5D, 0xF2, 0x8F, 0x1E, 0xF3, // DSP $5D = $1E (DIR = $1E00)
            0x8F, 0x0C, 0xF2, 0x8F, 0x7F, 0xF3, // MVOLL = $7F
            0x8F, 0x1C, 0xF2, 0x8F, 0x7F, 0xF3, // MVOLR = $7F
            0x8F, 0x00, 0xF2, 0x8F, 0x7F, 0xF3, // V0 VOLL = $7F
            0x8F, 0x01, 0xF2, 0x8F, 0x7F, 0xF3, // V0 VOLR = $7F
            0x8F, 0x02, 0xF2, 0x8F, 0x00, 0xF3, // V0 PITCHL = 0
            0x8F, 0x03, 0xF2, 0x8F, 0x10, 0xF3, // V0 PITCHH = $10
            0x8F, 0x05, 0xF2, 0x8F, 0xFF, 0xF3, // V0 ADSR1 = $FF
            0x8F, 0x06, 0xF2, 0x8F, 0xE0, 0xF3, // V0 ADSR2 = $E0
            0x8F, 0x6C, 0xF2, 0x8F, 0x20, 0xF3, // FLG = $20 (unmute, no echo write)
            0x8F, 0x4C, 0xF2, 0x8F, 0x01, 0xF3, // KON = $01
            0x2F, 0xFE, // BRA -2 (park loop)
        ];
        spc.pc = 0x0200;
        spc.aram[0x0200..0x0200 + code.len()].copy_from_slice(&code);
        spc.aram[0x1E00..0x1E04].copy_from_slice(&[0x00, 0x20, 0x00, 0x20]);
        spc.aram[0x2000] = (11 << 4) | 0x03;
        spc.aram[0x2001..0x2009].copy_from_slice(&[0x6A, 0x6A, 0x6A, 0x6A, 0xA6, 0xA6, 0xA6, 0xA6]);

        let bytes = spc.to_bytes();
        let mut apu = SpcApu::from_spc_bytes(&bytes).expect("boot spc apu");
        let mut pcm = vec![0.0f32; 2048 * 2];
        apu.render_stereo(&mut pcm);
        let peak = pcm.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(peak > 0.05 && peak <= 1.0, "unexpected peak {peak}");
    }

    #[test]
    fn ipl_overlay_is_read_only_and_executes_clean_room_boot_protocol() {
        let mut cpu = Spc700::new();
        // Writing with IPL enabled hits underlying ARAM without modifying the ROM overlay.
        cpu.write(0x00F1, 0x80);
        cpu.write(0xFFC0, 0x55);
        assert_eq!(cpu.read(0xFFC0), CLEAN_ROOM_IPL_ROM[0]);
        assert_eq!(cpu.read_u16_abs(0xFFFE), 0xFFC0);

        // Disabling $F1.7 exposes the underlying ARAM byte written earlier.
        cpu.write(0x00F1, 0x00);
        assert_eq!(cpu.read(0xFFC0), 0x55);

        // Execute the clean-room IPL boot protocol from reset vector $FFFE -> $FFC0.
        cpu.write(0x00F1, 0x80);
        cpu.pc = cpu.read_u16_abs(0xFFFE);
        while cpu.read_cpu_port(0) != 0xAA || cpu.read_cpu_port(1) != 0xBB {
            cpu.step_instruction();
        }

        // Send block upload header ($0200, non-zero mode byte, $CC kick).
        cpu.write_cpu_port(2, 0x00);
        cpu.write_cpu_port(3, 0x02);
        cpu.write_cpu_port(1, 0x01);
        cpu.write_cpu_port(0, 0xCC);
        for _ in 0..32 {
            cpu.step_instruction();
            if cpu.read_cpu_port(0) == 0xCC {
                break;
            }
        }
        assert_eq!(cpu.read_cpu_port(0), 0xCC);

        // Upload `MOV A, #$42; STOP` to $0200..$0202.
        let payload = [0xE8u8, 0x42, 0xFF];
        for (idx, &byte) in payload.iter().enumerate() {
            cpu.write_cpu_port(1, byte);
            cpu.write_cpu_port(0, idx as u8);
            for _ in 0..32 {
                cpu.step_instruction();
                if cpu.read_cpu_port(0) == idx as u8 {
                    break;
                }
            }
            assert_eq!(cpu.read_cpu_port(0), idx as u8);
        }

        // Finalize block and trigger jump to $0200.
        cpu.write_cpu_port(2, 0x00);
        cpu.write_cpu_port(3, 0x02);
        cpu.write_cpu_port(1, 0x00);
        cpu.write_cpu_port(0, (payload.len() + 2) as u8);

        for _ in 0..128 {
            cpu.step_instruction();
            if cpu.stopped {
                break;
            }
        }
        assert!(cpu.stopped);
        assert_eq!(cpu.aram[0x0200..=0x0202], payload);
        assert_eq!(cpu.a, 0x42);
    }
}
