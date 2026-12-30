use std::collections::BTreeSet;

use crate::events::collect_fn_starts;
use crate::events_mem::op_len;
use crate::events_ops::OBJ_SLOT_TABLE_BYTES;
use crate::export::ImportError;
use crate::maps::{INDOOR_LOCATION_COUNT, LOCATION_STRIDE, LOCATION_TABLE_OFFSET};
use crate::rom::RomImage;
use crate::text::EVENT_PTR_TABLE_OFFSET;
use crate::tilesets::decompress_snes_ptr;

/// One misaligned jump target discovered during bytecode auditing (strictly numeric).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MisalignedJumpSample {
    pub ev_id: usize,
    pub fn_start: usize,
    pub jump_pos: usize,
    pub opcode: u8,
    pub target: usize,
    /// `(offset, opcode, decoded_len)` pairs from `fn_start` up to `jump_pos`.
    pub prefix_ops: Vec<(usize, u8, usize)>,
    /// `(offset, opcode, decoded_len)` pairs walked between the jump and target.
    pub span_ops: Vec<(usize, u8, usize)>,
}

/// Truthful lowering outcome classification for a single Bank `$C0` event instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpcodeLoweringClass {
    /// Emits concrete script IR, control flow, or state/actor mutations.
    Implemented,
    /// Emits an approximate visual/timed cue (e.g. CGRAM flash or Mode 7 vignette).
    Approximated,
    /// Intentionally metadata/engine-lifecycle only (e.g. `0x00`/`0xB2` return or
    /// `0x80`..`0x83` sprite-load metadata consumed by the spawn extractor).
    MetadataOnly,
    /// Parsed for instruction length only; lowering currently emits no behavior.
    Unsupported,
    /// Truncated or malformed operand bytes.
    Malformed,
}

/// Strictly numeric clean-room coverage and boundary-alignment report for ROM event scripts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventAuditSummary {
    pub locations_bound: usize,
    pub unique_event_scripts: usize,
    pub total_objects: usize,
    pub total_handlers: usize,
    pub total_instructions: usize,
    pub decoded_instructions: usize,
    pub skipped_instructions: usize,
    pub implemented_instructions: usize,
    pub approximated_instructions: usize,
    pub metadata_only_instructions: usize,
    pub unsupported_instructions: usize,
    pub malformed_instructions: usize,
    pub jump_targets_checked: usize,
    pub jump_targets_aligned: usize,
    pub jump_targets_misaligned: usize,
    pub jump_targets_out_of_range: usize,
    pub jump_targets_truncated: usize,
    pub opcode_counts: [usize; 256],
    pub skipped_opcode_counts: [usize; 256],
    pub misaligned_by_opcode: [usize; 256],
    pub opcodes_in_misaligned_spans: [usize; 256],
    pub misaligned_samples: Vec<MisalignedJumpSample>,
    pub special_screen_args: std::collections::BTreeMap<u8, usize>,
    pub special_ff_args: std::collections::BTreeMap<u8, usize>,
}

impl Default for EventAuditSummary {
    fn default() -> Self {
        Self {
            locations_bound: 0,
            unique_event_scripts: 0,
            total_objects: 0,
            total_handlers: 0,
            total_instructions: 0,
            decoded_instructions: 0,
            skipped_instructions: 0,
            implemented_instructions: 0,
            approximated_instructions: 0,
            metadata_only_instructions: 0,
            unsupported_instructions: 0,
            malformed_instructions: 0,
            jump_targets_checked: 0,
            jump_targets_aligned: 0,
            jump_targets_misaligned: 0,
            jump_targets_out_of_range: 0,
            jump_targets_truncated: 0,
            opcode_counts: [0; 256],
            skipped_opcode_counts: [0; 256],
            misaligned_by_opcode: [0; 256],
            opcodes_in_misaligned_spans: [0; 256],
            misaligned_samples: Vec::new(),
            special_screen_args: std::collections::BTreeMap::new(),
            special_ff_args: std::collections::BTreeMap::new(),
        }
    }
}

impl EventAuditSummary {
    /// Percentage of scanned instructions currently modeled by the event decompiler.
    pub fn decoded_pct(&self) -> f64 {
        if self.total_instructions == 0 {
            0.0
        } else {
            (self.decoded_instructions as f64 * 100.0) / self.total_instructions as f64
        }
    }

    /// Top `limit` skipped opcodes sorted by descending count (`(opcode, count)`).
    pub fn top_skipped_opcodes(&self, limit: usize) -> Vec<(u8, usize)> {
        let mut entries: Vec<(u8, usize)> = self
            .skipped_opcode_counts
            .iter()
            .enumerate()
            .filter_map(|(op, &cnt)| (cnt > 0).then_some((op as u8, cnt)))
            .collect();
        entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        entries.truncate(limit);
        entries
    }

    /// Formats strictly numeric coverage and jump-alignment statistics.
    pub fn format_report(&self) -> String {
        self.format_report_with_options(false)
    }

    /// Formats strictly numeric coverage and jump-alignment statistics, optionally including
    /// per-site misaligned jump spans.
    pub fn format_report_with_options(&self, verbose: bool) -> String {
        let mut lines = vec![
            "Event bytecode audit:".to_string(),
            format!(
                "  locations_bound={} unique_scripts={} objects={} handlers={}",
                self.locations_bound,
                self.unique_event_scripts,
                self.total_objects,
                self.total_handlers
            ),
            format!(
                "  instructions: total={} decoded={} ({:.1}%) skipped={} [implemented={} approximated={} metadata_only={} unsupported={} malformed={}]",
                self.total_instructions,
                self.decoded_instructions,
                self.decoded_pct(),
                self.skipped_instructions,
                self.implemented_instructions,
                self.approximated_instructions,
                self.metadata_only_instructions,
                self.unsupported_instructions,
                self.malformed_instructions
            ),
            format!(
                "  jump_alignment: checked={} aligned={} misaligned={} out_of_range={} truncated={}",
                self.jump_targets_checked,
                self.jump_targets_aligned,
                self.jump_targets_misaligned,
                self.jump_targets_out_of_range,
                self.jump_targets_truncated
            ),
        ];

        let top_skipped = self.top_skipped_opcodes(25);
        if !top_skipped.is_empty() {
            lines.push("  top_skipped_opcodes:".to_string());
            for (op, cnt) in top_skipped {
                lines.push(format!("    0x{op:02X}: {cnt}"));
            }
        }

        let mut bad_jumps: Vec<(u8, usize)> = self
            .misaligned_by_opcode
            .iter()
            .enumerate()
            .filter_map(|(op, &cnt)| (cnt > 0).then_some((op as u8, cnt)))
            .collect();
        bad_jumps.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if !bad_jumps.is_empty() {
            lines.push("  misaligned_jump_opcodes:".to_string());
            for (op, cnt) in bad_jumps {
                lines.push(format!("    0x{op:02X}: {cnt}"));
            }
            let mut span_ops: Vec<(u8, usize)> = self
                .opcodes_in_misaligned_spans
                .iter()
                .enumerate()
                .filter_map(|(op, &cnt)| (cnt > 0).then_some((op as u8, cnt)))
                .collect();
            span_ops.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            span_ops.truncate(15);
            lines.push("  opcodes_in_misaligned_spans:".to_string());
            for (op, cnt) in span_ops {
                lines.push(format!("    0x{op:02X}: {cnt}"));
            }
            if verbose && !self.misaligned_samples.is_empty() {
                lines.push("  misaligned_jump_samples:".to_string());
                for sample in &self.misaligned_samples {
                    let prefix: Vec<String> = sample
                        .prefix_ops
                        .iter()
                        .map(|(off, op, ln)| format!("{off:#x}:0x{op:02X}/{ln}"))
                        .collect();
                    let ops: Vec<String> = sample
                        .span_ops
                        .iter()
                        .map(|(off, op, ln)| format!("{off:#x}:0x{op:02X}/{ln}"))
                        .collect();
                    lines.push(format!(
                        "    ev={:03} fn={:#x} jump={:#x} op=0x{:02X} -> target={:#x} prefix=[{}] span=[{}]",
                        sample.ev_id,
                        sample.fn_start,
                        sample.jump_pos,
                        sample.opcode,
                        sample.target,
                        prefix.join(", "),
                        ops.join(", ")
                    ));
                }
            }
        }

        if verbose && !self.special_screen_args.is_empty() {
            lines.push("  special_screen_0xC8_args:".to_string());
            for (arg, cnt) in &self.special_screen_args {
                lines.push(format!("    0x{arg:02X}: {cnt}"));
            }
        }
        if verbose && !self.special_ff_args.is_empty() {
            lines.push("  special_0xFF_args:".to_string());
            for (arg, cnt) in &self.special_ff_args {
                lines.push(format!("    0x{arg:02X}: {cnt}"));
            }
        }

        lines.join("\n")
    }
}

/// Classifies one Bank `$C0` event instruction at `ev[pos..pos+ln]` by its actual lowering
/// outcome instead of a static opcode allowlist.
pub fn classify_event_instruction(ev: &[u8], pos: usize, ln: usize) -> OpcodeLoweringClass {
    let Some(&op) = ev.get(pos) else {
        return OpcodeLoweringClass::Malformed;
    };
    if pos + ln > ev.len() || ln == 0 {
        return OpcodeLoweringClass::Malformed;
    }
    match op {
        // Intentional lifecycle / actor-table / string-table metadata ops.
        0x00 | 0x0B | 0x80..=0x83 | 0xB2 | 0xB8 | 0xE3 => OpcodeLoweringClass::MetadataOnly,
        // Special-screen dispatch `0xC8 <arg>`: classify only actually lowered modes as implemented.
        0xC8 => {
            if ln < 2 {
                OpcodeLoweringClass::Malformed
            } else if matches!(ev[pos + 1], 0x00 | 0x40 | 0x41 | 0x80..=0xBF | 0xC0..=0xC7) {
                OpcodeLoweringClass::Implemented
            } else {
                OpcodeLoweringClass::Unsupported
            }
        }
        // Volume ramp `0xEB`: zero target stops music, non-zero ramps music volume scale.
        0xEB => {
            if ln < 3 {
                OpcodeLoweringClass::Malformed
            } else {
                OpcodeLoweringClass::Implemented
            }
        }
        // Sound command `0xEC`: only music (`0x10`, `0x11`, `0x14`) and SFX (`0x18..=0x1A`) lower.
        0xEC => {
            if ln < 4 {
                OpcodeLoweringClass::Malformed
            } else if matches!(ev[pos + 1], 0x10 | 0x11 | 0x14 | 0x18..=0x1A) {
                OpcodeLoweringClass::Implemented
            } else {
                OpcodeLoweringClass::Unsupported
            }
        }
        // Inline WRAM copy `0x4E`: only bank `$7F` offsets `< 0x0200` lower.
        0x4E => {
            if ln < 6 {
                OpcodeLoweringClass::Malformed
            } else if ev[pos + 3] == 0x7F && u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]) < 0x0200
            {
                OpcodeLoweringClass::Implemented
            } else {
                OpcodeLoweringClass::Unsupported
            }
        }
        // Color-math / PPU effect opcodes: only specific modes actually emit fades.
        0x88 => {
            if ln >= 5 && matches!(ev[pos + 1] & 0xF0, 0x40 | 0x50) {
                OpcodeLoweringClass::Approximated
            } else {
                OpcodeLoweringClass::Unsupported
            }
        }
        0x2E => {
            if ln >= 6 && matches!(ev[pos + 1] & 0xF0, 0x40 | 0x50) {
                OpcodeLoweringClass::Approximated
            } else {
                OpcodeLoweringClass::Unsupported
            }
        }
        0xFE => {
            if ln >= 18 {
                OpcodeLoweringClass::Approximated
            } else {
                OpcodeLoweringClass::Malformed
            }
        }
        // Explicitly unimplemented BG3 credits/overlay text opcodes (length parsed only).
        0x29 | 0x2F => OpcodeLoweringClass::Unsupported,
        // Special `0xFF <subop>` dispatch: distinguish implemented vs approximated vs unsupported.
        0xFF => {
            if ln < 2 {
                OpcodeLoweringClass::Malformed
            } else {
                match ev[pos + 1] {
                    0x00 | 0x02 | 0x60 | 0x9F => OpcodeLoweringClass::Implemented,
                    0x07 | 0x09 | 0x23..=0x2F | 0x61 | 0x63 | 0x80..=0x83 | 0x90..=0x9E => {
                        OpcodeLoweringClass::Approximated
                    }
                    _ => OpcodeLoweringClass::Unsupported,
                }
            }
        }
        // Concrete implemented control-flow, state, movement, dialogue, battle, and audio ops.
        0x02..=0x0A
        | 0x0C..=0x28
        | 0x2A..=0x2D
        | 0x30..=0x39
        | 0x3B..=0x3C
        | 0x3F..=0x44
        | 0x47..=0x4D
        | 0x4F..=0x6D
        | 0x6F
        | 0x71..=0x73
        | 0x75..=0x77
        | 0x7A
        | 0x7C..=0x7F
        | 0x84
        | 0x87
        | 0x89..=0x92
        | 0x94..=0x9A
        | 0x9C..=0xA1
        | 0xA6..=0xB1
        | 0xB3..=0xB7
        | 0xB9..=0xBD
        | 0xC0..=0xC4
        | 0xC7
        | 0xC9..=0xDA
        | 0xDC..=0xE2
        | 0xE4..=0xE8
        | 0xEA
        | 0xED..=0xEE
        | 0xF0..=0xF4
        | 0xF8..=0xFA => OpcodeLoweringClass::Implemented,
        _ => OpcodeLoweringClass::Unsupported,
    }
}

/// Returns whether `opcode` has a non-unsupported lowering path for its base form.
pub const fn is_decoded_event_opcode(opcode: u8) -> bool {
    matches!(
        opcode,
        0x00 | 0x02..=0x28
            | 0x2A..=0x2E
            | 0x30..=0x39
            | 0x3B..=0x3C
            | 0x3F..=0x44
            | 0x47..=0x6D
            | 0x6F
            | 0x71..=0x73
            | 0x75..=0x77
            | 0x7A
            | 0x7C..=0x84
            | 0x87..=0x92
            | 0x94..=0x9A
            | 0x9C..=0xA1
            | 0xA6..=0xBD
            | 0xC0..=0xC4
            | 0xC7..=0xDA
            | 0xDC..=0xE8
            | 0xEA..=0xEE
            | 0xF0..=0xF4
            | 0xF8..=0xFA
            | 0xFE..=0xFF
    )
}

/// Scans all location event bytecode blobs in `rom` and computes strictly numeric coverage metrics.
pub fn audit_location_events(rom: &RomImage) -> Result<EventAuditSummary, ImportError> {
    let mut summary = EventAuditSummary::default();
    let mut seen_events = BTreeSet::new();

    for loc_id in 0..INDOOR_LOCATION_COUNT {
        let rec = rom.slice(
            LOCATION_TABLE_OFFSET + loc_id * LOCATION_STRIDE,
            LOCATION_STRIDE,
        )?;
        let ev_id = usize::from(u16::from_le_bytes([rec[8], rec[9]]));
        let ptr_off = EVENT_PTR_TABLE_OFFSET + ev_id * 3;
        if ptr_off + 3 > rom.bytes().len() {
            continue;
        }
        let ptr24 = rom.read_u24(ptr_off)?;
        let Some(ev) = decompress_snes_ptr(rom, ptr24)?.filter(|bytes| {
            !bytes.is_empty() && bytes.len() > usize::from(bytes[0]) * OBJ_SLOT_TABLE_BYTES
        }) else {
            continue;
        };
        summary.locations_bound += 1;
        if !seen_events.insert(ev_id) {
            continue;
        }

        let n_objs = usize::from(ev[0]);
        if n_objs == 0 {
            continue;
        }
        summary.unique_event_scripts += 1;
        summary.total_objects += n_objs;

        let fn_starts = collect_fn_starts(&ev, n_objs);
        for (i, &start) in fn_starts.iter().enumerate() {
            let end = fn_starts.get(i + 1).copied().unwrap_or(ev.len());
            if start >= end {
                continue;
            }
            summary.total_handlers += 1;
            audit_fn_slice(ev_id, &ev, start, end, &mut summary);
        }
    }

    Ok(summary)
}

fn audit_fn_slice(
    ev_id: usize,
    ev: &[u8],
    start: usize,
    end: usize,
    summary: &mut EventAuditSummary,
) {
    let mut boundaries = BTreeSet::new();
    let mut pos = start;
    while pos < end {
        boundaries.insert(pos);
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        pos += ln;
    }
    boundaries.insert(end);

    pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        let idx = usize::from(op);
        summary.total_instructions += 1;
        summary.opcode_counts[idx] += 1;
        match classify_event_instruction(ev, pos, ln) {
            OpcodeLoweringClass::Implemented => {
                summary.implemented_instructions += 1;
                summary.decoded_instructions += 1;
            }
            OpcodeLoweringClass::Approximated => {
                summary.approximated_instructions += 1;
                summary.decoded_instructions += 1;
            }
            OpcodeLoweringClass::MetadataOnly => {
                summary.metadata_only_instructions += 1;
                summary.decoded_instructions += 1;
            }
            OpcodeLoweringClass::Unsupported => {
                summary.unsupported_instructions += 1;
                summary.skipped_instructions += 1;
                summary.skipped_opcode_counts[idx] += 1;
            }
            OpcodeLoweringClass::Malformed => {
                summary.malformed_instructions += 1;
                summary.skipped_instructions += 1;
                summary.skipped_opcode_counts[idx] += 1;
            }
        }
        if op == 0xC8 && ln >= 2 {
            *summary.special_screen_args.entry(ev[pos + 1]).or_insert(0) += 1;
        }
        if op == 0xFF && ln >= 2 {
            *summary.special_ff_args.entry(ev[pos + 1]).or_insert(0) += 1;
        }

        match classify_jump_target(ev, pos, ln, start, end) {
            JumpTargetCheck::NotAJump => {}
            JumpTargetCheck::OutOfRange => {
                summary.jump_targets_checked += 1;
                summary.jump_targets_out_of_range += 1;
                summary.misaligned_by_opcode[idx] += 1;
            }
            JumpTargetCheck::Truncated => {
                summary.jump_targets_checked += 1;
                summary.jump_targets_truncated += 1;
                summary.misaligned_by_opcode[idx] += 1;
            }
            JumpTargetCheck::InRange(target) => {
                summary.jump_targets_checked += 1;
                if boundaries.contains(&target) {
                    summary.jump_targets_aligned += 1;
                } else {
                    summary.jump_targets_misaligned += 1;
                    summary.misaligned_by_opcode[idx] += 1;
                    let (lo, hi) = if target >= pos {
                        (pos + ln, target)
                    } else {
                        (target, pos)
                    };
                    let mut cur = lo;
                    let mut span_ops = Vec::new();
                    while cur < hi && cur < end {
                        let span_op = ev[cur];
                        summary.opcodes_in_misaligned_spans[usize::from(span_op)] += 1;
                        let sln = op_len(ev, cur, end).min(end - cur).max(1);
                        if summary.misaligned_samples.len() < 32 && span_ops.len() < 16 {
                            span_ops.push((cur, span_op, sln));
                        }
                        cur += sln;
                    }
                    if summary.misaligned_samples.len() < 32 {
                        let mut prefix_ops = Vec::new();
                        let mut p = start;
                        while p < pos && p < end {
                            let pop = ev[p];
                            let pln = op_len(ev, p, end).min(end - p).max(1);
                            prefix_ops.push((p, pop, pln));
                            p += pln;
                        }
                        if prefix_ops.len() > 24 {
                            prefix_ops = prefix_ops.split_off(prefix_ops.len() - 24);
                        }
                        summary.misaligned_samples.push(MisalignedJumpSample {
                            ev_id,
                            fn_start: start,
                            jump_pos: pos,
                            opcode: op,
                            target,
                            prefix_ops,
                            span_ops,
                        });
                    }
                }
            }
        }

        pos += ln;
    }
}

enum JumpTargetCheck {
    NotAJump,
    InRange(usize),
    OutOfRange,
    Truncated,
}

fn classify_jump_target(
    ev: &[u8],
    pos: usize,
    ln: usize,
    start: usize,
    end: usize,
) -> JumpTargetCheck {
    let op = ev[pos];
    let target = match op {
        0x10 | 0x2D | 0x30 | 0x31 | 0x34..=0x39 | 0x3B | 0x3C | 0x3F..=0x44 => {
            if ln != 2 {
                return JumpTargetCheck::Truncated;
            }
            Some(pos + 1 + usize::from(ev[pos + 1]))
        }
        0x11 => {
            if ln != 2 {
                return JumpTargetCheck::Truncated;
            }
            let back = usize::from(ev[pos + 1]);
            (pos + 1 >= back && pos + 1 - back >= start).then(|| pos + 1 - back)
        }
        0x12 | 0x14 | 0x15 | 0x16 => {
            if ln != 5 {
                return JumpTargetCheck::Truncated;
            }
            Some(pos + 4 + usize::from(ev[pos + 4]))
        }
        0x13 => {
            if ln != 6 {
                return JumpTargetCheck::Truncated;
            }
            Some(pos + 5 + usize::from(ev[pos + 5]))
        }
        0xCC => {
            if ln != 4 {
                return JumpTargetCheck::Truncated;
            }
            Some(pos + 3 + usize::from(ev[pos + 3]))
        }
        0x18 | 0x1A | 0x27 | 0x28 | 0xCF | 0xD2 => {
            if ln != 3 {
                return JumpTargetCheck::Truncated;
            }
            Some(pos + 2 + usize::from(ev[pos + 2]))
        }
        _ => return JumpTargetCheck::NotAJump,
    };
    match target {
        Some(t) if t >= start && t <= end => JumpTargetCheck::InRange(t),
        _ => JumpTargetCheck::OutOfRange,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rom::HIROM_4MB_SIZE;
    use crate::test_lzss::wrap_lzss_literals;

    #[test]
    fn audits_synthetic_event_coverage_and_jump_alignment() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        let loc0 = LOCATION_TABLE_OFFSET;
        rom_bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());

        let code_base = 1 + OBJ_SLOT_TABLE_BYTES;
        let mut ev = vec![0u8; code_base];
        ev[0] = 1;
        let fn0 = ev.len();
        // 0x16 (5B, jumps +2 over 1B 0xFC), 0xFC (1B skipped), 0x00 (1B decoded)
        ev.extend_from_slice(&[0x16, 0x00, 0x01, 0x06, 0x02, 0xFC, 0x00]);
        let rel = (fn0 - 1) as u16;
        for slot in 0..16 {
            let off = 1 + slot * 2;
            ev[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        }

        let lz = wrap_lzss_literals(&ev);
        rom_bytes[0x37_0000..0x37_0000 + lz.len()].copy_from_slice(&lz);
        rom_bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let summary = audit_location_events(&rom).expect("audit");
        assert_eq!(summary.unique_event_scripts, 1);
        assert_eq!(summary.total_instructions, 3);
        assert_eq!(summary.decoded_instructions, 2);
        assert_eq!(summary.skipped_instructions, 1);
        assert_eq!(summary.jump_targets_checked, 1);
        assert_eq!(summary.jump_targets_aligned, 1);
        assert_eq!(summary.jump_targets_misaligned, 0);
        assert_eq!(summary.top_skipped_opcodes(5), vec![(0xFC, 1)]);
    }

    #[test]
    fn op_len_keeps_0x13_0x60_and_0xcb_jumps_aligned() {
        let ev = [
            0x13, 0x06, 0x10, 0x00, 0x00, 0x07, // 6B: jumps +7 from pos+5 -> pos+12 (0x00)
            0x60, 0x01, 0x00, 0x06, // 4B
            0xCB, 0x02, // 2B
            0x00, // pos=12 (jump target!)
        ];
        let mut summary = EventAuditSummary::default();
        audit_fn_slice(0, &ev, 0, ev.len(), &mut summary);
        assert_eq!(summary.total_instructions, 4);
        assert_eq!(summary.jump_targets_checked, 1);
        assert_eq!(summary.jump_targets_aligned, 1);
        assert_eq!(summary.jump_targets_misaligned, 0);
    }

    #[test]
    fn counts_0xe4_and_0xe5_as_decoded_8_byte_ops_with_aligned_jumps() {
        assert!(is_decoded_event_opcode(0xE4));
        assert!(is_decoded_event_opcode(0xE5));
        let ev = [
            0x16, 0x42, 0x40, 0x86, 0x11, // 5B: jumps +17 from pos+4 -> pos+21 (0x00)
            0xE4, 19, 2, 27, 12, 19, 18, 0x2F, // 8B sync CopyTiles
            0xE5, 19, 18, 27, 28, 19, 2, 0x2F, // 8B VRAM CopyTiles
            0x00, // pos=21 (aligned jump target)
        ];
        let mut summary = EventAuditSummary::default();
        audit_fn_slice(0, &ev, 0, ev.len(), &mut summary);
        assert_eq!(summary.total_instructions, 4);
        assert_eq!(summary.decoded_instructions, 4);
        assert_eq!(summary.skipped_instructions, 0);
        assert_eq!(summary.jump_targets_checked, 1);
        assert_eq!(summary.jump_targets_aligned, 1);
        assert_eq!(summary.jump_targets_misaligned, 0);
    }

    #[test]
    fn aligns_0xcc_gold_branch_0xc9_count_0xce_sub_gold_and_tracks_0xc8_args() {
        let ev = [
            0xC9, 0x02, 0x10, // 3B count_item
            0xCC, 0x64, 0x00, 0x04, // 4B has_gold -> pos+3+4 = pos+7 (0xC8)
            0xCE, 0x64, 0x00, // 3B take_gold
            0xC8, 0x00, // 2B open_party_switch
            0xC8, 0xC0, // 2B rename_character
            0x00, // 1B return
        ];
        let mut summary = EventAuditSummary::default();
        audit_fn_slice(42, &ev, 0, ev.len(), &mut summary);
        assert_eq!(summary.total_instructions, 6);
        assert_eq!(summary.decoded_instructions, 6);
        assert_eq!(summary.jump_targets_checked, 1);
        assert_eq!(summary.jump_targets_aligned, 1);
        assert_eq!(summary.jump_targets_misaligned, 0);
        assert_eq!(summary.special_screen_args.get(&0x00), Some(&1));
        assert_eq!(summary.special_screen_args.get(&0xC0), Some(&1));
        assert!(
            summary
                .format_report_with_options(true)
                .contains("special_screen_0xC8_args")
        );
    }

    #[test]
    fn aligns_2byte_button_branches_and_counts_all_remaining_bank_c0_opcodes_decoded() {
        let ev = [
            0x30, 0x05, // 2B dash held -> pos+1+5 = pos+6 (0x41)
            0x38, 0x03, // 2B left pressed -> pos+1+3 = pos+6 (0x41)
            0x39, 0x01, // 2B right pressed -> pos+1+1 = pos+6 (0x41)
            0x41, 0x05, // 2B cancel latched -> pos+1+5 = pos+12 (0xC7)
            0x47, 0x04, // 2B frame delay
            0x33, 0x02, // 2B sprite palette slot
            0xC7, 0x08, // 2B give_item_var
            0xD5, 0x04, 0x01, // 3B equip_item
            0x08, // 1B collision off
            0x09, // 1B collision on
            0xFF, 0x82, // 2B portal effect
            0x00, // 1B return
        ];
        let mut summary = EventAuditSummary::default();
        audit_fn_slice(71, &ev, 0, ev.len(), &mut summary);
        assert_eq!(summary.total_instructions, 12);
        assert_eq!(summary.decoded_instructions, 12);
        assert_eq!(summary.skipped_instructions, 0);
        assert_eq!(summary.jump_targets_checked, 4);
        assert_eq!(summary.jump_targets_aligned, 4);
        assert_eq!(summary.jump_targets_misaligned, 0);
    }

    #[test]
    fn audit_counts_unimplemented_color_and_ff_ops_as_unsupported_and_tracks_bad_jumps() {
        let ev = [
            0x29, 0x01, // 2B unsupported PPU op
            0x2F, 0x02, 0x00, // 3B unsupported color-math op
            0xFF, 0xAA, // 2B unsupported 0xFF subcommand
            0x10, 0xFF, // 2B out-of-range forward jump
            0x11, 0xFF, // 2B underflowing backward jump
            0x16, 0x00, // truncated 5B jump at end of slice
        ];
        let mut summary = EventAuditSummary::default();
        audit_fn_slice(99, &ev, 0, ev.len(), &mut summary);
        assert_eq!(summary.unsupported_instructions, 3);
        assert_eq!(summary.skipped_instructions, 3);
        assert_eq!(summary.jump_targets_checked, 3);
        assert_eq!(summary.jump_targets_out_of_range, 2);
        assert_eq!(summary.jump_targets_truncated, 1);
    }

    #[test]
    fn audit_classifies_0xeb_volume_ramp_and_0xf9_0xfa_partial_heals_as_implemented() {
        let ev = [
            0xEB, 0x20, 0x80, // 3B non-zero volume ramp -> set_music_volume
            0xEB, 0x00, 0x00, // 3B zero target -> stop_music
            0xF9, // 1B heal_party_hp
            0xFA, // 1B heal_party_mp
            0x00, // 1B return
        ];
        let mut summary = EventAuditSummary::default();
        audit_fn_slice(101, &ev, 0, ev.len(), &mut summary);
        assert_eq!(summary.total_instructions, 5);
        assert_eq!(summary.decoded_instructions, 5);
        assert_eq!(summary.implemented_instructions, 4);
        assert_eq!(summary.metadata_only_instructions, 1);
        assert_eq!(summary.skipped_instructions, 0);
        assert_eq!(
            classify_event_instruction(&[0xEB, 0x20], 0, 2),
            OpcodeLoweringClass::Malformed
        );
    }
}
