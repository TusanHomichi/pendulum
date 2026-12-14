use super::{OVERWORLD_PALETTES_OFFSET, OVERWORLD_SCRIPTS_OFFSET, OverworldEraHeader};
use crate::export::ImportError;
use crate::graphics::decode_palette_bgr555;
use crate::rom::RomImage;
use crate::tilesets::decompress_snes_ptr;
use pendulum_schema::PaletteKeyframeAnim;

const SCRIPT_BASE: u16 = 0x0400;
const FRAME_BASE: u16 = 0xc000;
const OVERWORLD_SUBPAL_BYTES: usize = 16 * 2;
const WAIT_COUNTER: u8 = 0x22;
const STATUS: u16 = 0x0294;
const PAUSED: u8 = 1 << 4;

/// Bank $C2:2C8B starts the entry task at $7F:0400. Header 11 selects
/// the frame bank at $7E:C000, and header 22 selects the task script.
/// Only top-level tasks on the default entry path can start a map clock.
pub(crate) fn extract_overworld_palette_keyframes(
    rom: &RomImage,
    hdr: &OverworldEraHeader,
) -> Result<Vec<PaletteKeyframeAnim>, ImportError> {
    let (Some(kf), Some(script)) = (hdr.keyframe_palette_idx, hdr.script_idx) else {
        return Ok(Vec::new());
    };
    let load = |table: usize, index: usize| -> Result<_, ImportError> {
        let ptr = rom.read_u24(table + index * 3)?;
        decompress_snes_ptr(rom, ptr)
    };
    let Some(bank) = load(OVERWORLD_PALETTES_OFFSET, kf)? else {
        return Ok(Vec::new());
    };
    let Some(script) = load(OVERWORLD_SCRIPTS_OFFSET, script)? else {
        return Ok(Vec::new());
    };
    Ok(entry_spawns(&script)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|addr| parse_overworld_palette_task(&script, &bank, addr))
        .collect())
}

/// Only decode the instructions used in the startup path and palette tasks
/// ($C2:0F63 dispatch, $C2:0F91 handlers). An unsupported or short instruction
/// invalidates the path. Bytes inside another operation are never scanned.
#[derive(Debug, PartialEq, Eq)]
enum Op {
    Setup,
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

struct Task<'a> {
    script: &'a [u8],
    pc: u16,
}

impl Task<'_> {
    fn next(&mut self) -> Option<Op> {
        let start = usize::from(self.pc.checked_sub(SCRIPT_BASE)?);
        let at = self.script.get(start..)?;
        let branch = |offset: u8| self.pc.checked_add_signed(i16::from(offset as i8));
        let (op, size) = match *at {
            [0x00, ..] => (Op::Setup, 1),
            [0x29, _, ..] => (Op::Setup, 2),
            [0x10 | 0x34 | 0x35, _, _, ..] => (Op::Setup, 3),
            [0x13, _, _, _, ..] => (Op::Setup, 4),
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
    fn delay(&mut self) -> Option<u16> {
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

/// Follow the initial zero-flag branches, stopping at the first yield. A
/// later spawn would need its own start time. Calls are separate scripts,
/// whose conditional effects are outside this default-entry model.
fn entry_spawns(script: &[u8]) -> Option<Vec<u16>> {
    let mut entry = Task {
        script,
        pc: SCRIPT_BASE,
    };
    let mut targets = Vec::new();
    let mut visited = std::collections::BTreeSet::new();
    while visited.insert(entry.pc) {
        match entry.next()? {
            Op::Wait(0) => return None,
            Op::End | Op::Wait(_) => return Some(targets),
            Op::Spawn(addr) => {
                if !targets.contains(&addr) {
                    targets.push(addr);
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

fn parse_overworld_palette_task(
    script: &[u8],
    bank: &[u8],
    target: u16,
) -> Option<PaletteKeyframeAnim> {
    let mut task = Task { script, pc: target };
    // $C2:186B resumes after N active ticks. The first copy without a wait
    // executes on active tick 1.
    let mut initial_delay_ticks = 1u16;
    let (loop_head, mut op) = loop {
        let address = task.pc;
        match task.next()? {
            Op::Wait(0) => return None,
            Op::Wait(n) => initial_delay_ticks = initial_delay_ticks.checked_add(u16::from(n))?,
            op => break (address, op),
        }
    };
    let mut frames = Vec::new();
    let mut timing = None;
    while let Op::Copy { frame, subpalette } = op {
        let delay = task.delay()?;
        if *timing.get_or_insert((subpalette, delay)) != (subpalette, delay) {
            return None;
        }
        let bytes = bank.get(frame..frame + OVERWORLD_SUBPAL_BYTES)?;
        frames.push(decode_palette_bgr555(bytes, false));
        op = task.next()?;
    }
    if op != Op::Jump(loop_head) || frames.len() < 2 {
        return None;
    }
    let (subpalette, interval_ticks) = timing?;
    Some(PaletteKeyframeAnim {
        start_index: subpalette * 16,
        interval_ticks,
        initial_delay_ticks,
        frames,
    })
}

#[cfg(test)]
mod tests;
