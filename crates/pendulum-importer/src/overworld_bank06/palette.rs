#[cfg(test)]
use super::OVERWORLD_SCRIPTS_OFFSET;
use super::entry::{LoadedOverworldScript, OVERWORLD_SUBPAL_BYTES, Op, Task};
#[cfg(test)]
use super::entry::{PAUSED, SCRIPT_BASE, STATUS, WAIT_COUNTER, walk_overworld_entry};
use super::{OVERWORLD_PALETTES_OFFSET, OverworldEraHeader};
use crate::export::ImportError;
use crate::graphics::decode_palette_bgr555;
use crate::rom::RomImage;
use crate::tilesets::decompress_snes_ptr;
use pendulum_schema::PaletteKeyframeAnim;

/// Bank $C2:2C8B starts the entry task at $7F:0400. Header 11 selects
/// the frame bank at $7E:C000, and header 22 selects the task script.
/// Only top-level tasks on the default entry path can start a map clock.
pub(crate) fn extract_overworld_palette_keyframes_with_script(
    rom: &RomImage,
    hdr: &OverworldEraHeader,
    script: Option<&LoadedOverworldScript>,
) -> Result<Vec<PaletteKeyframeAnim>, ImportError> {
    let (Some(kf), Some(loaded)) = (hdr.keyframe_palette_idx, script) else {
        return Ok(Vec::new());
    };
    let Some(entry) = loaded.entry.as_ref() else {
        return Ok(Vec::new());
    };
    let ptr_off = OVERWORLD_PALETTES_OFFSET + kf * 3;
    if ptr_off + 3 > rom.bytes().len() {
        return Ok(Vec::new());
    }
    let ptr = rom.read_u24(ptr_off)?;
    let Some(bank) = decompress_snes_ptr(rom, ptr)? else {
        return Ok(Vec::new());
    };
    Ok(entry
        .spawns
        .iter()
        .copied()
        .filter_map(|addr| parse_overworld_palette_task(&loaded.bytes, &bank, addr))
        .collect())
}

#[cfg(test)]
fn entry_spawns(script: &[u8]) -> Option<Vec<u16>> {
    walk_overworld_entry(script).map(|state| state.spawns)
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
