use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{DialogueEntry, DialogueTable, RecordEntry, RecordTable};

use crate::export::ImportError;
use crate::lzss::decompress_lzss;
use crate::rom::RomImage;

/// Verified US v1.0 file offset of the 128-entry compressed text substring pointer table.
pub const SUBSTRING_DICT_OFFSET: usize = 0x1E_FA00;
const SUBSTRING_DICT_BANK_BASE: usize = 0x1E_0000;
const SUBSTRING_DICT_LEN: usize = 128;

/// Verified US v1.0 file offset of the 512-entry location metadata table (14 bytes each).
pub const LOCATION_TABLE_OFFSET: usize = 0x36_0000;
const LOCATION_COUNT: usize = 512;
const LOCATION_STRIDE: usize = 14;

/// Verified US v1.0 file offset of the 3-byte HiROM pointer table for location event scripts.
pub const EVENT_PTR_TABLE_OFFSET: usize = 0x3C_F9F0;

const MAX_EVENT_BYTES: usize = 64 * 1024;
const MAX_STRING_BYTES: usize = 4096;

/// Dictionary expanding single-byte substring tokens (`0x21..=0x9F`) in ROM strings.
#[derive(Debug, Clone, Default)]
pub struct SubstringDictionary {
    entries: Vec<Vec<u8>>,
}

impl SubstringDictionary {
    /// Builds a substring dictionary directly from raw glyph-byte entries (useful in tests).
    pub fn from_entries(entries: Vec<Vec<u8>>) -> Self {
        Self { entries }
    }

    /// Loads the 128-entry substring dictionary from a US v1.0 4 MiB HiROM image.
    pub fn load_from_rom(rom: &RomImage) -> Result<Self, ImportError> {
        let mut entries = Vec::with_capacity(SUBSTRING_DICT_LEN);
        for i in 0..SUBSTRING_DICT_LEN {
            let ptr16 = usize::from(rom.read_u16(SUBSTRING_DICT_OFFSET + i * 2)?);
            let entry_offset = SUBSTRING_DICT_BANK_BASE + ptr16;
            let len = usize::from(rom.read_u8(entry_offset)?);
            let raw = rom.slice(entry_offset + 1, len)?;
            entries.push(raw.to_vec());
        }
        Ok(Self { entries })
    }

    fn get(&self, token: u8) -> Option<&[u8]> {
        let idx = usize::from(token.checked_sub(0x21)?);
        self.entries.get(idx).map(Vec::as_slice)
    }
}

/// Decodes one ROM font byte (`0xA0..=0xFF`) into its ASCII character representation.
pub const fn decode_glyph(byte: u8) -> Option<char> {
    match byte {
        0xA0..=0xB9 => Some(((byte - 0xA0) + b'A') as char),
        0xBA..=0xD3 => Some(((byte - 0xBA) + b'a') as char),
        0xD4..=0xDD => Some(((byte - 0xD4) + b'0') as char),
        0xDE => Some('!'),
        0xDF => Some('?'),
        0xE0 => Some('/'),
        0xE1 | 0xE2 => Some('"'),
        0xE3 => Some(':'),
        0xE4 => Some('&'),
        0xE5 => Some('('),
        0xE6 => Some(')'),
        0xE7 => Some('\''),
        0xE8 => Some('.'),
        0xE9 => Some(','),
        0xEA => Some('='),
        0xEB => Some('-'),
        0xEC => Some('+'),
        0xED => Some('%'),
        0xEE => Some('.'),
        0xEF | 0xF0 | 0xFF => Some(' '),
        _ => None,
    }
}

/// Decodes a fixed-width ROM name record, optionally skipping a leading item/tech icon byte.
pub fn decode_fixed_name(raw: &[u8], skip_leading_icon: bool) -> String {
    let slice =
        if skip_leading_icon && !raw.is_empty() && matches!(raw[0], 0x20..=0x3F | 0xEF | 0xFF) {
            &raw[1..]
        } else {
            raw
        };
    let text: String = slice.iter().filter_map(|&b| decode_glyph(b)).collect();
    text.trim_end().to_string()
}

/// Decodes a `0x00`-terminated compressed string into display lines.
pub fn decode_compressed_lines(bytes: &[u8], dict: &SubstringDictionary) -> Vec<String> {
    let limit = bytes.len().min(MAX_STRING_BYTES);
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut i = 0usize;

    while i < limit {
        let b = bytes[i];
        i += 1;

        match b {
            0x00 => break,
            // Delay opcode carries one byte argument.
            0x03 => {
                if i < limit {
                    i += 1;
                }
            }
            0x05..=0x0C => {
                let trimmed = current.trim_end().to_string();
                if !trimmed.is_empty() || !lines.is_empty() {
                    lines.push(trimmed);
                }
                current.clear();
            }
            0x13..=0x19 => {
                current.push_str(&format!("{{pc{}}}", b - 0x13));
            }
            0x1A => current.push_str("{vehicle}"),
            0x1B => current.push_str("{leader}"),
            0x1C => current.push_str("{member1}"),
            0x1D => current.push_str("{member2}"),
            0x1E => current.push_str("{nickname}"),
            0x1F => current.push_str("{item}"),
            0x20 => current.push_str("{tech}"),
            0x21..=0x9F => {
                if let Some(sub) = dict.get(b) {
                    for &sb in sub {
                        if let Some(ch) = decode_glyph(sb) {
                            current.push(ch);
                        }
                    }
                }
            }
            0xA0..=0xFF => {
                if let Some(ch) = decode_glyph(b) {
                    current.push(ch);
                }
            }
            0x01..=0x12 => {}
        }
    }

    let tail = current.trim_end().to_string();
    if !tail.is_empty() {
        lines.push(tail);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// Decodes a `0x00`-terminated compressed string into a single trimmed line.
pub fn decode_compressed_inline(bytes: &[u8], dict: &SubstringDictionary) -> String {
    decode_compressed_lines(bytes, dict)
        .join(" ")
        .trim()
        .to_string()
}

/// Scans location event scripts for `0xB8` string-table bindings and extracts all dialogue tables.
pub fn extract_dialogue_tables(
    rom: &RomImage,
    dict: &SubstringDictionary,
) -> Result<BTreeMap<String, DialogueTable>, ImportError> {
    let mut event_ids = BTreeSet::new();
    for idx in 0..LOCATION_COUNT {
        let ev_id = rom.read_u16(LOCATION_TABLE_OFFSET + idx * LOCATION_STRIDE + 8)?;
        event_ids.insert(ev_id);
    }

    let mut discovered_tables: BTreeMap<u32, (usize, usize)> = BTreeMap::new();
    let rom_len = rom.bytes().len();

    for ev_id in event_ids {
        let ptr_off = EVENT_PTR_TABLE_OFFSET + usize::from(ev_id) * 3;
        if ptr_off + 3 > rom_len {
            continue;
        }
        let ptr24 = rom.read_u24(ptr_off)?;
        if !(0xC0_0000..=0xFF_FFFF).contains(&ptr24) {
            continue;
        }
        let Some(file_off) = RomImage::snes_to_file_offset(ptr24) else {
            continue;
        };
        let avail = MAX_EVENT_BYTES.min(rom_len.saturating_sub(file_off));
        let Ok(ev) = decompress_lzss(rom.slice(file_off, avail)?, MAX_EVENT_BYTES) else {
            // Skip known unused sentinel/stub event slots that do not hold valid LZSS streams.
            continue;
        };
        if ev.is_empty() {
            continue;
        }

        let code_start = 1 + usize::from(ev[0]) * 32;
        if code_start >= ev.len() {
            continue;
        }

        for j in code_start..ev.len().saturating_sub(3) {
            if ev[j] != 0xB8 || !(0xC0..=0xFF).contains(&ev[j + 3]) {
                continue;
            }
            let addr =
                u32::from(ev[j + 1]) | (u32::from(ev[j + 2]) << 8) | (u32::from(ev[j + 3]) << 16);
            if discovered_tables.contains_key(&addr) {
                continue;
            }
            if let Some(validated) = validate_dialogue_table(rom, addr) {
                discovered_tables.insert(addr, validated);
            }
        }
    }

    let mut out = BTreeMap::new();
    for (addr, (file_off, count)) in discovered_tables {
        let bank_base = file_off & 0x3F_0000;
        let mut records = BTreeMap::new();

        for idx in 0..count {
            let str_ptr = usize::from(rom.read_u16(file_off + idx * 2)?);
            let start = bank_base + str_ptr;
            let avail = MAX_STRING_BYTES.min(rom_len.saturating_sub(start));
            let lines = decode_compressed_lines(rom.slice(start, avail)?, dict);
            if lines.is_empty() {
                continue;
            }
            records.insert(
                format!("dlg.{addr:06x}.{idx:03}"),
                RecordEntry::Value(DialogueEntry {
                    speaker: None,
                    portrait: None,
                    lines,
                }),
            );
        }

        if !records.is_empty() {
            out.insert(format!("bank_{addr:06x}"), RecordTable(records));
        }
    }

    Ok(out)
}

fn validate_dialogue_table(rom: &RomImage, addr24: u32) -> Option<(usize, usize)> {
    let f = RomImage::snes_to_file_offset(addr24)?;
    let off16 = f & 0xFFFF;
    let p0 = usize::from(rom.read_u16(f).ok()?);
    if p0 <= off16 || p0 >= 0xFFF8 || !(p0 - off16).is_multiple_of(2) {
        return None;
    }

    let cnt = (p0 - off16) / 2;
    if !(2..=512).contains(&cnt) {
        return None;
    }

    let mut first_two = [0usize; 2];
    for idx in 0..cnt {
        let ptr = usize::from(rom.read_u16(f + idx * 2).ok()?);
        if !(p0..=0xFFF8).contains(&ptr) {
            return None;
        }
        if let Some(slot) = first_two.get_mut(idx) {
            *slot = ptr;
        }
    }

    let bank_base = f & 0x3F_0000;
    let rom_len = rom.bytes().len();
    for ptr in first_two {
        let start = bank_base + ptr;
        let avail = 512.min(rom_len.saturating_sub(start));
        if !rom.slice(start, avail).ok()?.contains(&0x00) {
            return None;
        }
    }

    Some((f, cnt))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_ascii(s: &str) -> Vec<u8> {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' => 0xA0 + (b - b'A'),
                b'a'..=b'z' => 0xBA + (b - b'a'),
                b'0'..=b'9' => 0xD4 + (b - b'0'),
                b'!' => 0xDE,
                b'?' => 0xDF,
                b'/' => 0xE0,
                b' ' => 0xEF,
                _ => 0xEF,
            })
            .collect()
    }

    #[test]
    fn decodes_fixed_names_with_and_without_leading_icon() {
        let mut with_icon = vec![0x20];
        with_icon.extend(encode_ascii("Iron Blade  "));
        assert_eq!(decode_fixed_name(&with_icon, true), "Iron Blade");

        let without_icon = encode_ascii("Slime   ");
        assert_eq!(decode_fixed_name(&without_icon, false), "Slime");
    }

    #[test]
    fn expands_dictionary_tokens_control_codes_and_line_breaks() {
        let dict =
            SubstringDictionary::from_entries(vec![encode_ascii("the "), encode_ascii("Hero")]);

        // "Hello {pc0}!\n<delay 0x10>Find the Hero!"
        let mut raw = Vec::new();
        raw.extend(encode_ascii("Hello "));
        raw.push(0x13); // {pc0}
        raw.push(0xDE); // '!'
        raw.push(0x05); // line break
        raw.push(0x03); // delay opcode
        raw.push(0x10); // delay arg (skipped)
        raw.extend(encode_ascii("Find "));
        raw.push(0x21); // dict[0] = "the "
        raw.push(0x22); // dict[1] = "Hero"
        raw.push(0xDE); // '!'
        raw.push(0x00); // terminator

        let lines = decode_compressed_lines(&raw, &dict);
        assert_eq!(lines, vec!["Hello {pc0}!", "Find the Hero!"]);
        assert_eq!(
            decode_compressed_inline(&raw, &dict),
            "Hello {pc0}! Find the Hero!"
        );
    }
}
