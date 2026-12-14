use std::collections::BTreeSet;

use super::{OVERWORLD_SCRIPTS_OFFSET, OverworldEraHeader};
use crate::export::ImportError;
use crate::rom::RomImage;
use crate::tilesets::decompress_snes_ptr;

pub(super) const SCRIPT_BASE: u16 = 0x0400;
pub(super) const FRAME_BASE: u16 = 0xc000;
pub(super) const OVERWORLD_SUBPAL_BYTES: usize = 16 * 2;
pub(super) const WAIT_COUNTER: u8 = 0x22;
pub(super) const STATUS: u16 = 0x0294;
pub(super) const PAUSED: u8 = 1 << 4;

/// Bank `$C2:0143..$C2:015D` PPU mirror direct-page addresses and default values on overworld entry.
pub(crate) const REG_BGMODE: u16 = 0x001E;
pub(crate) const REG_TM: u16 = 0x0041;
pub(crate) const REG_TS: u16 = 0x0042;
pub(crate) const REG_CGWSEL: u16 = 0x0045;
pub(crate) const REG_CGADSUB: u16 = 0x0046;

pub(crate) const DEFAULT_BGMODE: u8 = 0x09;
pub(crate) const DEFAULT_TM: u8 = 0x17;
pub(crate) const DEFAULT_TS: u8 = 0x13;
pub(crate) const DEFAULT_CGWSEL: u8 = 0x00;
pub(crate) const DEFAULT_CGADSUB: u8 = 0x00;

/// Decoded default-entry Bank `$06` script state before the first yield/end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverworldEntryState {
    pub spawns: Vec<u16>,
    pub native_tasks: Vec<u16>,
    pub bgmode: u8,
    pub tm: u8,
    pub ts: u8,
    pub cgwsel: u8,
    pub cgadsub: u8,
}

impl Default for OverworldEntryState {
    fn default() -> Self {
        Self {
            spawns: Vec::new(),
            native_tasks: Vec::new(),
            bgmode: DEFAULT_BGMODE,
            tm: DEFAULT_TM,
            ts: DEFAULT_TS,
            cgwsel: DEFAULT_CGWSEL,
            cgadsub: DEFAULT_CGADSUB,
        }
    }
}

impl OverworldEntryState {
    fn write_mirror(&mut self, addr: u16, value: u8) {
        match addr {
            REG_BGMODE => self.bgmode = value,
            REG_TM => self.tm = value,
            REG_TS => self.ts = value,
            REG_CGWSEL => self.cgwsel = value,
            REG_CGADSUB => self.cgadsub = value,
            _ => {}
        }
    }
}

/// Decompressed overworld era script plus its validated default-entry walk.
#[derive(Debug, Clone)]
pub(crate) struct LoadedOverworldScript {
    pub bytes: Vec<u8>,
    pub entry: Option<OverworldEntryState>,
}

/// Loads and walks `hdr.script_idx` (`$C6:FFE0`) once so palette keyframes and BG3 overlays
/// share one entry-script parse.
pub(crate) fn load_overworld_script(
    rom: &RomImage,
    hdr: &OverworldEraHeader,
) -> Result<Option<LoadedOverworldScript>, ImportError> {
    let Some(script_idx) = hdr.script_idx else {
        return Ok(None);
    };
    let ptr_off = OVERWORLD_SCRIPTS_OFFSET + script_idx * 3;
    if ptr_off + 3 > rom.bytes().len() {
        return Ok(None);
    }
    let ptr = rom.read_u24(ptr_off)?;
    let Some(bytes) = decompress_snes_ptr(rom, ptr)? else {
        return Ok(None);
    };
    let entry = walk_overworld_entry(&bytes);
    Ok(Some(LoadedOverworldScript { bytes, entry }))
}

/// Only decode the instructions used in the startup path and palette tasks
/// ($C2:0F63 dispatch, $C2:0F91 handlers). An unsupported or short instruction
/// invalidates the path. Bytes inside another operation are never scanned.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Op {
    Setup,
    Stz(u16),
    Sta(u16, u8),
    NativeTask(u16),
    Spawn(u16),
    Jump(u16),
    BitBranch {
        set: bool,
        address: u16,
        mask: u8,
        target: u16,
    },
    Wait(u8),
    SetCounter(u8),
    CountDown(u16),
    Call(u16),
    Return,
    Copy {
        frame: usize,
        subpalette: u8,
    },
    End,
}

pub(super) struct Task<'a> {
    pub(super) script: &'a [u8],
    pub(super) pc: u16,
}

impl Task<'_> {
    pub(super) fn next(&mut self) -> Option<Op> {
        let start = usize::from(self.pc.checked_sub(SCRIPT_BASE)?);
        let at = self.script.get(start..)?;
        let branch = |offset: u8| self.pc.checked_add_signed(i16::from(offset as i8));
        let (op, size) = match *at {
            [0x00, ..] => (Op::Setup, 1),
            [0x29, _, ..] => (Op::Setup, 2),
            [0x10, lo, hi, ..] => (Op::Stz(u16::from_le_bytes([lo, hi])), 3),
            [0x34, _, _, ..] => (Op::Setup, 3),
            [0x35, lo, hi, ..] => (Op::NativeTask(u16::from_le_bytes([lo, hi])), 3),
            [0x13, lo, hi, val, ..] => (Op::Sta(u16::from_le_bytes([lo, hi]), val), 4),
            [0x09 | 0x43, lo, hi, 0x7f, ..] => (Op::Spawn(u16::from_le_bytes([lo, hi])), 4),
            [0x09 | 0x43, _, _, _, ..] => (Op::Setup, 4),
            [0x1a, lo, hi, ..] => (Op::Jump(u16::from_le_bytes([lo, hi]).checked_add(1)?), 3),
            [kind @ (0x26 | 0x27), lo, hi, mask, offset, ..] => (
                Op::BitBranch {
                    set: kind == 0x26,
                    address: u16::from_le_bytes([lo, hi]),
                    mask,
                    target: branch(offset)?,
                },
                5,
            ),
            [0x04, lo, hi, 0x7e, subpalette @ 0..=7, 0, ..] => {
                // $C2:10CD queues $C2:1DD4. Only instantaneous BG subpalette
                // copies from a complete, aligned frame have this wire form.
                let frame = usize::from(u16::from_le_bytes([lo, hi]).checked_sub(FRAME_BASE)?);
                if !frame.is_multiple_of(OVERWORLD_SUBPAL_BYTES) {
                    return None;
                }
                (Op::Copy { frame, subpalette }, 6)
            }
            [0x0d, WAIT_COUNTER, count, ..] => (Op::SetCounter(count), 3),
            [0x1b, WAIT_COUNTER, offset, ..] => (Op::CountDown(branch(offset)?), 3),
            [0x36, lo, hi, ..] => (Op::Call(u16::from_le_bytes([lo, hi])), 3),
            [0x37, ..] => (Op::Return, 1),
            [0x38, ticks, ..] => (Op::Wait(ticks), 2),
            [0x06 | 0x41 | 0x52, ..] => (Op::End, 1),
            _ => return None,
        };
        self.pc = self.pc.checked_add(size)?;
        Some(op)
    }

    /// The bit test and the counted back edge must both return to WAIT 1.
    /// A time delay with another condition cannot use the active map clock.
    pub(super) fn delay(&mut self) -> Option<u16> {
        let ticks = match self.next()? {
            Op::Wait(ticks) => ticks,
            Op::SetCounter(ticks) => {
                let Op::Call(pc) = self.next()? else {
                    return None;
                };
                let mut wait = Task {
                    script: self.script,
                    pc,
                };
                let paused = Op::BitBranch {
                    set: true,
                    address: STATUS,
                    mask: PAUSED,
                    target: pc,
                };
                if wait.next()? != Op::Wait(1)
                    || wait.next()? != paused
                    || wait.next()? != Op::CountDown(pc)
                    || wait.next()? != Op::Return
                {
                    return None;
                }
                ticks
            }
            _ => return None,
        };
        (ticks != 0).then_some(u16::from(ticks))
    }
}

/// Follows the initial zero-flag branches from `$7F:0400`, tracking PPU mirror writes,
/// top-level task spawns, and Bank `$C2` native task installs until the first yield/end.
pub(crate) fn walk_overworld_entry(script: &[u8]) -> Option<OverworldEntryState> {
    let mut entry = Task {
        script,
        pc: SCRIPT_BASE,
    };
    let mut state = OverworldEntryState::default();
    let mut visited = BTreeSet::new();
    while visited.insert(entry.pc) {
        match entry.next()? {
            Op::Wait(0) => return None,
            Op::End | Op::Wait(_) => return Some(state),
            Op::Stz(addr) => state.write_mirror(addr, 0),
            Op::Sta(addr, val) => state.write_mirror(addr, val),
            Op::NativeTask(fn_addr) => {
                if !state.native_tasks.contains(&fn_addr) {
                    state.native_tasks.push(fn_addr);
                }
            }
            Op::Spawn(addr) => {
                if !state.spawns.contains(&addr) {
                    state.spawns.push(addr);
                }
            }
            Op::Jump(addr)
            | Op::BitBranch {
                set: false,
                target: addr,
                ..
            } => entry.pc = addr,
            Op::BitBranch { set: true, .. } | Op::Setup | Op::Call(_) => {}
            _ => return None,
        }
    }
    None
}
