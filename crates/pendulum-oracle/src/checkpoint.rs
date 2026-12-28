use std::collections::BTreeMap;
use std::fmt;

use pendulum_core::sim::{parse_rom_flag_name, parse_rom_var_name};
use pendulum_core::{GameDatabase, SaveData, WorldSim, effective_character_stats};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Standard SNES WRAM dump length (`$7E:0000..$7F:FFFF`, 128 KiB).
pub const WRAM_DUMP_SIZE: usize = 128 * 1024;
/// Standard HiROM battery SRAM length (8 KiB, 3 save slots of `0x0A00` bytes).
pub const SRAM_DUMP_SIZE: usize = 8 * 1024;
const SRAM_SLOT_STRIDE: usize = 0x0A00;
const SRAM_SLOT_COUNT: usize = 3;

const WRAM_LOCATION_OFFSET: usize = 0x0100;
const WRAM_CHAR_STATS_OFFSET: usize = 0x2600;
const WRAM_PARTY_OFFSET: usize = 0x2980;
const WRAM_GOLD_OFFSET: usize = 0x2C53;
const WRAM_STORY_FLAGS_OFFSET: usize = 0x1_0000; // $7F:0000 inside 128 KiB WRAM dump
const STORY_FLAGS_LEN: usize = 0x0200;

const CHAR_RECORD_STRIDE: usize = 0x50;
const CHAR_COUNT: usize = 7;
const OVERWORLD_LOC_BASE: u16 = 0x01F0;
const OVERWORLD_LOC_COUNT: u16 = 7;

// Relative to the selected slot. Each span matched its live WRAM counterpart
// at both menu saves, before and after a battle. The story bank crosses $800.
const SRAM_CHAR_STATS_OFFSET: usize = 0x0200;
const SRAM_PARTY_OFFSET: usize = 0x0580;
const SRAM_GOLD_OFFSET: usize = 0x05E0;
const SRAM_LOCATION_OFFSET: usize = 0x05F3;
const SRAM_STORY_FLAGS_OFFSET: usize = 0x0603;

/// Errors raised when parsing OG cartridge WRAM/SRAM snapshots or JSON checkpoints.
#[derive(Debug, Error)]
pub enum CheckpointError {
    #[error("WRAM dump must be at least {WRAM_DUMP_SIZE} bytes, got {actual}")]
    InvalidWramSize { actual: usize },
    #[error("SRAM dump must be at least {SRAM_DUMP_SIZE} bytes, got {actual}")]
    InvalidSramSize { actual: usize },
    #[error("SRAM save slot {slot} out of range (expected 0..{SRAM_SLOT_COUNT})")]
    InvalidSramSlot { slot: usize },
    #[error("SRAM save slot {slot} is erased")]
    ErasedSramSlot { slot: usize },
    #[error("checkpoint JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Per-character RPG snapshot captured at a playthrough checkpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointCharacter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_hp: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mp: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defense: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magic: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magic_defense: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Cumulative experience, as stored at character record offsets +19..=21.
    pub exp: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tech_points: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_techs: Option<usize>,
}

/// Emulator-agnostic playthrough state snapshot for OG-cartridge-vs-Pendulum parity checks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointSnapshot {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storyline: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gold: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub party: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub flags: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub characters: BTreeMap<String, CheckpointCharacter>,
}

/// Tolerance policy applied when comparing a reference OG checkpoint against Pendulum state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointTolerance {
    pub max_stat_delta: u32,
    pub check_gold: bool,
    pub check_party: bool,
    pub check_story_flags: bool,
}

impl Default for CheckpointTolerance {
    fn default() -> Self {
        Self {
            max_stat_delta: 0,
            check_gold: true,
            check_party: true,
            check_story_flags: true,
        }
    }
}

/// One detected divergence between an OG cartridge reference checkpoint and Pendulum state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointDivergence {
    MapId {
        expected: String,
        actual: Option<String>,
    },
    Storyline {
        expected: u8,
        actual: Option<u8>,
    },
    Gold {
        expected: u32,
        actual: Option<u32>,
    },
    Party {
        expected: Vec<String>,
        actual: Vec<String>,
    },
    StoryFlag {
        flag: String,
        expected: bool,
        actual: bool,
    },
    StoryVar {
        var: String,
        expected: u16,
        actual: u16,
    },
    MissingCharacter {
        character: String,
    },
    UnexpectedCharacter {
        character: String,
    },
    UnprojectedStory,
    CharacterField {
        character: String,
        field: &'static str,
        expected: u32,
        actual: Option<u32>,
    },
}

impl fmt::Display for CheckpointDivergence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnprojectedStory => {
                write!(f, "story address outside the bank or conflicting aliases")
            }
            Self::UnexpectedCharacter { character } => {
                write!(f, "unexpected character {character}")
            }
            Self::MapId { expected, actual } => {
                write!(f, "map_id expected '{expected}', got {actual:?}")
            }
            Self::Storyline { expected, actual } => {
                write!(f, "storyline expected 0x{expected:02X}, got {actual:?}")
            }
            Self::Gold { expected, actual } => {
                write!(f, "gold expected {expected}, got {actual:?}")
            }
            Self::Party { expected, actual } => {
                write!(f, "party expected {expected:?}, got {actual:?}")
            }
            Self::StoryFlag {
                flag,
                expected,
                actual,
            } => write!(f, "flag '{flag}' expected {expected}, got {actual}"),
            Self::StoryVar {
                var,
                expected,
                actual,
            } => write!(f, "var '{var}' expected {expected}, got {actual}"),
            Self::MissingCharacter { character } => {
                write!(
                    f,
                    "character '{character}' missing from Pendulum checkpoint"
                )
            }
            Self::CharacterField {
                character,
                field,
                expected,
                actual,
            } => write!(f, "{character}.{field} expected {expected}, got {actual:?}"),
        }
    }
}

/// Result summary for comparing one reference checkpoint against Pendulum state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointReport {
    pub label: String,
    pub checks_passed: usize,
    pub divergences: Vec<CheckpointDivergence>,
}

impl CheckpointReport {
    pub fn is_clean(&self) -> bool {
        self.divergences.is_empty()
    }

    pub fn format_summary(&self) -> String {
        let status = if self.is_clean() { "PASS" } else { "FAIL" };
        let mut out = format!(
            "checkpoint '{}' {status} ({} check(s) passed, {} divergence(s))",
            self.label,
            self.checks_passed,
            self.divergences.len()
        );
        for div in &self.divergences {
            out.push_str(&format!("\n  - {div}"));
        }
        out
    }
}

/// Decodes a raw 128 KiB SNES WRAM dump (`$7E:0000..$7F:FFFF`) into a [`CheckpointSnapshot`].
pub fn parse_wram_checkpoint(
    label: impl Into<String>,
    wram: &[u8],
) -> Result<CheckpointSnapshot, CheckpointError> {
    if wram.len() < WRAM_DUMP_SIZE {
        return Err(CheckpointError::InvalidWramSize { actual: wram.len() });
    }
    let loc_raw = u16::from_le_bytes([wram[WRAM_LOCATION_OFFSET], wram[WRAM_LOCATION_OFFSET + 1]]);
    let map_id = decode_location_id(loc_raw);
    let story_slice = &wram[WRAM_STORY_FLAGS_OFFSET..WRAM_STORY_FLAGS_OFFSET + STORY_FLAGS_LEN];
    let storyline = story_slice[0];
    let (vars, flags) = decode_story_bank(story_slice);
    let party = decode_party_slots(&wram[WRAM_PARTY_OFFSET..WRAM_PARTY_OFFSET + 3]);
    let gold = decode_u24_le(&wram[WRAM_GOLD_OFFSET..WRAM_GOLD_OFFSET + 3]);
    let characters = decode_characters(
        &wram[WRAM_CHAR_STATS_OFFSET..WRAM_CHAR_STATS_OFFSET + CHAR_COUNT * CHAR_RECORD_STRIDE],
    );

    Ok(CheckpointSnapshot {
        label: label.into(),
        map_id,
        storyline: Some(storyline),
        gold: Some(gold),
        party,
        flags,
        vars,
        characters,
    })
}

/// Decodes one slot (`0..3`) from an 8 KiB SNES battery SRAM dump (`.srm`) into a [`CheckpointSnapshot`].
pub fn parse_sram_slot_checkpoint(
    label: impl Into<String>,
    sram: &[u8],
    slot: usize,
) -> Result<CheckpointSnapshot, CheckpointError> {
    if sram.len() < SRAM_DUMP_SIZE {
        return Err(CheckpointError::InvalidSramSize { actual: sram.len() });
    }
    if slot >= SRAM_SLOT_COUNT {
        return Err(CheckpointError::InvalidSramSlot { slot });
    }
    let base = slot * SRAM_SLOT_STRIDE;
    let slice = &sram[base..base + SRAM_SLOT_STRIDE];
    if slice.iter().all(|&byte| byte == 0xff) {
        return Err(CheckpointError::ErasedSramSlot { slot });
    }
    let loc_raw =
        u16::from_le_bytes([slice[SRAM_LOCATION_OFFSET], slice[SRAM_LOCATION_OFFSET + 1]]);
    let map_id = decode_location_id(loc_raw);
    let story_slice = &slice[SRAM_STORY_FLAGS_OFFSET..SRAM_STORY_FLAGS_OFFSET + STORY_FLAGS_LEN];
    let storyline = story_slice[0];
    let (vars, flags) = decode_story_bank(story_slice);
    let party = decode_party_slots(&slice[SRAM_PARTY_OFFSET..SRAM_PARTY_OFFSET + 3]);
    let gold = decode_u24_le(&slice[SRAM_GOLD_OFFSET..SRAM_GOLD_OFFSET + 3]);
    let characters = decode_characters(
        &slice[SRAM_CHAR_STATS_OFFSET..SRAM_CHAR_STATS_OFFSET + CHAR_COUNT * CHAR_RECORD_STRIDE],
    );

    Ok(CheckpointSnapshot {
        label: label.into(),
        map_id,
        storyline: Some(storyline),
        gold: Some(gold),
        party,
        flags,
        vars,
        characters,
    })
}

/// Captures a [`CheckpointSnapshot`] directly from a live Pendulum [`WorldSim`],
/// honoring both mounted pack rules and any attached progression provider
/// (preserving `None` if cumulative EXP overflows `u32`).
pub fn checkpoint_from_world_sim(label: impl Into<String>, sim: &WorldSim) -> CheckpointSnapshot {
    let mut snapshot = checkpoint_from_save_data(label, &sim.to_save_data(), sim.db());
    for (id, ch) in &mut snapshot.characters {
        if sim.db().characters.contains_key(id) && sim.party_vitals(id).is_some() {
            ch.exp = sim.character_cumulative_exp(id);
        }
    }
    snapshot
}

/// Captures a [`CheckpointSnapshot`] from a serialized Pendulum [`SaveData`] and its [`GameDatabase`].
pub fn checkpoint_from_save_data(
    label: impl Into<String>,
    save: &SaveData,
    db: &GameDatabase,
) -> CheckpointSnapshot {
    // WorldSim removes zero-valued variables from the save.
    let storyline = u8::try_from(save.vars.get("rom_7f0000").copied().unwrap_or(0)).ok();
    let mut characters = BTreeMap::new();
    for (id, vitals) in &save.party_vitals {
        let Some(def) = db.characters.get(id) else {
            // Keep the slot visible even for callers decoding an unvalidated save.
            characters.insert(id.clone(), CheckpointCharacter::default());
            continue;
        };
        let level = vitals.level;
        // The importer reads base stats at character offsets +11..14 and
        // +17, the same fields as decode_characters. Equipment is separate.
        let stats = effective_character_stats(def, level, None, &db.items);
        let tp = vitals.tech_points;
        let known_techs = pendulum_core::learned_single_techs(def, tp, &db.techs).len();
        characters.insert(
            id.clone(),
            CheckpointCharacter {
                level: Some(level),
                max_hp: Some(vitals.max_hp),
                max_mp: Some(vitals.max_mp),
                power: Some(stats.power),
                defense: Some(stats.defense),
                speed: Some(stats.speed),
                magic: Some(stats.magic),
                magic_defense: Some(stats.magic_defense),
                exp: vitals.cumulative_exp_with_rules(def, &db.rules),
                tech_points: Some(tp),
                known_techs: Some(known_techs),
            },
        );
    }

    CheckpointSnapshot {
        label: label.into(),
        map_id: Some(save.map_id.clone()),
        storyline,
        gold: Some(save.gold),
        party: save.party.clone(),
        flags: save.flags.clone(),
        vars: save.vars.clone(),
        characters,
    }
}

/// A dump represents the entire story bank, party and character table. Unlike a
/// partial JSON reference, absent entries in these domains mean zero or empty.
pub fn compare_cartridge(
    mut reference: CheckpointSnapshot,
    actual: &CheckpointSnapshot,
    tolerance: CheckpointTolerance,
) -> CheckpointReport {
    let mut actual = actual.clone();
    let mut unprojected = 0;
    if tolerance.check_story_flags {
        unprojected += project_bank(&mut actual.vars, &mut reference.vars, parse_rom_var_name);
        unprojected += project_bank(&mut actual.flags, &mut reference.flags, |name| {
            parse_rom_flag_name(name).map(|(offset, _)| offset)
        });
    }
    let mut report = compare_checkpoints(&reference, &actual, tolerance);
    for _ in 0..unprojected {
        report
            .divergences
            .push(CheckpointDivergence::UnprojectedStory);
    }
    if tolerance.check_party && reference.party.is_empty() {
        if actual.party.is_empty() {
            report.checks_passed += 1;
        } else {
            report.divergences.push(CheckpointDivergence::Party {
                expected: Vec::new(),
                actual: actual.party.clone(),
            });
        }
    }
    for character in actual.characters.keys() {
        if !reference.characters.contains_key(character) {
            report
                .divergences
                .push(CheckpointDivergence::UnexpectedCharacter {
                    character: character.clone(),
                });
        }
    }
    report
}

// Both spellings of a hex address refer to the same byte. Include native-only
// set bits and nonzero variables without counting thousands of implicit zeros.
fn project_bank<T: Copy + Default + Eq>(
    native: &mut BTreeMap<String, T>,
    reference: &mut BTreeMap<String, T>,
    address: impl Fn(&str) -> Option<u16>,
) -> usize {
    let mut failures = 0;
    for (key, value) in std::mem::take(native) {
        let Some(offset) = address(&key) else {
            continue;
        };
        if usize::from(offset) >= STORY_FLAGS_LEN {
            failures += usize::from(value != T::default());
            continue;
        }
        let key = key.to_ascii_lowercase();
        if value != T::default() {
            reference.entry(key.clone()).or_default();
        }
        if native
            .insert(key, value)
            .is_some_and(|prior| prior != value)
        {
            failures += 1;
        }
    }
    failures
}

/// Compare only the fields specified by a potentially partial JSON reference.
pub fn compare_checkpoints(
    reference: &CheckpointSnapshot,
    actual: &CheckpointSnapshot,
    tolerance: CheckpointTolerance,
) -> CheckpointReport {
    let mut checks_passed = 0usize;
    let mut divergences = Vec::new();

    if let Some(expected_map) = &reference.map_id {
        if actual.map_id.as_deref() == Some(expected_map.as_str()) {
            checks_passed += 1;
        } else {
            divergences.push(CheckpointDivergence::MapId {
                expected: expected_map.clone(),
                actual: actual.map_id.clone(),
            });
        }
    }

    if let Some(expected_story) = reference.storyline {
        if actual.storyline == Some(expected_story) {
            checks_passed += 1;
        } else {
            divergences.push(CheckpointDivergence::Storyline {
                expected: expected_story,
                actual: actual.storyline,
            });
        }
    }

    if tolerance.check_gold
        && let Some(expected_gold) = reference.gold
    {
        if actual.gold == Some(expected_gold) {
            checks_passed += 1;
        } else {
            divergences.push(CheckpointDivergence::Gold {
                expected: expected_gold,
                actual: actual.gold,
            });
        }
    }

    if tolerance.check_party && !reference.party.is_empty() {
        if actual.party == reference.party {
            checks_passed += 1;
        } else {
            divergences.push(CheckpointDivergence::Party {
                expected: reference.party.clone(),
                actual: actual.party.clone(),
            });
        }
    }

    if tolerance.check_story_flags {
        for (flag, &expected) in &reference.flags {
            let got = actual.flags.get(flag).copied().unwrap_or(false);
            if got == expected {
                checks_passed += 1;
            } else {
                divergences.push(CheckpointDivergence::StoryFlag {
                    flag: flag.clone(),
                    expected,
                    actual: got,
                });
            }
        }
        for (var, &expected) in &reference.vars {
            let got = actual.vars.get(var).copied().unwrap_or(0);
            if got == expected {
                checks_passed += 1;
            } else {
                divergences.push(CheckpointDivergence::StoryVar {
                    var: var.clone(),
                    expected,
                    actual: got,
                });
            }
        }
    }

    for (char_id, ref_char) in &reference.characters {
        let Some(act_char) = actual.characters.get(char_id) else {
            divergences.push(CheckpointDivergence::MissingCharacter {
                character: char_id.clone(),
            });
            continue;
        };
        check_char_field(
            char_id,
            "level",
            ref_char.level.map(u32::from),
            act_char.level.map(u32::from),
            0,
            &mut checks_passed,
            &mut divergences,
        );
        check_char_field(
            char_id,
            "max_hp",
            ref_char.max_hp,
            act_char.max_hp,
            tolerance.max_stat_delta,
            &mut checks_passed,
            &mut divergences,
        );
        check_char_field(
            char_id,
            "max_mp",
            ref_char.max_mp.map(u32::from),
            act_char.max_mp.map(u32::from),
            tolerance.max_stat_delta,
            &mut checks_passed,
            &mut divergences,
        );
        check_char_field(
            char_id,
            "power",
            ref_char.power.map(u32::from),
            act_char.power.map(u32::from),
            tolerance.max_stat_delta,
            &mut checks_passed,
            &mut divergences,
        );
        check_char_field(
            char_id,
            "defense",
            ref_char.defense.map(u32::from),
            act_char.defense.map(u32::from),
            tolerance.max_stat_delta,
            &mut checks_passed,
            &mut divergences,
        );
        check_char_field(
            char_id,
            "speed",
            ref_char.speed.map(u32::from),
            act_char.speed.map(u32::from),
            tolerance.max_stat_delta,
            &mut checks_passed,
            &mut divergences,
        );
        check_char_field(
            char_id,
            "magic",
            ref_char.magic.map(u32::from),
            act_char.magic.map(u32::from),
            tolerance.max_stat_delta,
            &mut checks_passed,
            &mut divergences,
        );
        check_char_field(
            char_id,
            "magic_defense",
            ref_char.magic_defense.map(u32::from),
            act_char.magic_defense.map(u32::from),
            tolerance.max_stat_delta,
            &mut checks_passed,
            &mut divergences,
        );
        check_char_field(
            char_id,
            "exp",
            ref_char.exp,
            act_char.exp,
            tolerance.max_stat_delta,
            &mut checks_passed,
            &mut divergences,
        );
        check_char_field(
            char_id,
            "tech_points",
            ref_char.tech_points.map(u32::from),
            act_char.tech_points.map(u32::from),
            tolerance.max_stat_delta,
            &mut checks_passed,
            &mut divergences,
        );
        check_char_field(
            char_id,
            "known_techs",
            ref_char.known_techs.map(|v| v as u32),
            act_char.known_techs.map(|v| v as u32),
            0,
            &mut checks_passed,
            &mut divergences,
        );
    }

    CheckpointReport {
        label: reference.label.clone(),
        checks_passed,
        divergences,
    }
}

fn check_char_field(
    char_id: &str,
    field: &'static str,
    expected: Option<u32>,
    actual: Option<u32>,
    tol: u32,
    checks_passed: &mut usize,
    divergences: &mut Vec<CheckpointDivergence>,
) {
    let Some(exp_val) = expected else {
        return;
    };
    if actual.is_some_and(|act_val| act_val.abs_diff(exp_val) <= tol) {
        *checks_passed += 1;
    } else {
        divergences.push(CheckpointDivergence::CharacterField {
            character: char_id.to_string(),
            field,
            expected: exp_val,
            actual,
        });
    }
}

fn decode_location_id(loc_raw: u16) -> Option<String> {
    let loc_id = loc_raw & 0x01FF;
    if (OVERWORLD_LOC_BASE..OVERWORLD_LOC_BASE + OVERWORLD_LOC_COUNT).contains(&loc_id) {
        Some(format!("ow_{:02}", loc_id - OVERWORLD_LOC_BASE))
    } else {
        Some(format!("loc_{loc_id:03}"))
    }
}

fn decode_u24_le(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

fn decode_party_slots(slots: &[u8]) -> Vec<String> {
    let mut party = Vec::new();
    for &raw in slots {
        if usize::from(raw) < CHAR_COUNT {
            let id = format!("pc_{raw}");
            if !party.contains(&id) {
                party.push(id);
            }
        }
    }
    party
}

fn decode_story_bank(story: &[u8]) -> (BTreeMap<String, u16>, BTreeMap<String, bool>) {
    let mut vars = BTreeMap::new();
    let mut flags = BTreeMap::new();
    for (offset, &byte) in story.iter().enumerate() {
        if offset == 0 || byte != 0 {
            vars.insert(format!("rom_7f{offset:04x}"), u16::from(byte));
        }
        if byte != 0 {
            for bit in 0..8u8 {
                if (byte & (1 << bit)) != 0 {
                    flags.insert(format!("rom_7f{offset:04x}_b{bit}"), true);
                }
            }
        }
    }
    (vars, flags)
}

fn decode_characters(buf: &[u8]) -> BTreeMap<String, CheckpointCharacter> {
    let mut chars = BTreeMap::new();
    for i in 0..CHAR_COUNT {
        let c = &buf[i * CHAR_RECORD_STRIDE..(i + 1) * CHAR_RECORD_STRIDE];
        let level = c[18];
        let max_hp = u32::from(u16::from_le_bytes([c[5], c[6]]));
        if level == 0 && max_hp == 0 {
            continue;
        }
        let max_mp = u16::from_le_bytes([c[9], c[10]]);
        let exp = decode_u24_le(&c[19..22]);
        chars.insert(
            format!("pc_{i}"),
            CheckpointCharacter {
                level: Some(level),
                max_hp: Some(max_hp),
                max_mp: Some(max_mp),
                power: Some(u16::from(c[11])),
                defense: Some(u16::from(c[12])),
                speed: Some(u16::from(c[13])),
                magic: Some(u16::from(c[14])),
                magic_defense: Some(u16::from(c[17])),
                exp: Some(exp),
                tech_points: None,
                known_techs: None,
            },
        );
    }
    chars
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_wram() -> Vec<u8> {
        let mut wram = vec![0u8; WRAM_DUMP_SIZE];
        // Location 0x0003 -> loc_003
        wram[WRAM_LOCATION_OFFSET..WRAM_LOCATION_OFFSET + 2].copy_from_slice(&3u16.to_le_bytes());
        // Storyline 0x1E + flag $7F0020 bit 2
        wram[WRAM_STORY_FLAGS_OFFSET] = 0x1E;
        wram[WRAM_STORY_FLAGS_OFFSET + 0x20] = 0x04;
        // Active party: pc_0, pc_1, empty (0x80)
        wram[WRAM_PARTY_OFFSET..WRAM_PARTY_OFFSET + 3].copy_from_slice(&[0, 1, 0x80]);
        // Gold: 1250
        wram[WRAM_GOLD_OFFSET..WRAM_GOLD_OFFSET + 3].copy_from_slice(&[0xE2, 0x04, 0x00]);
        // pc_0 stats at $7E:2600
        let pc0 = WRAM_CHAR_STATS_OFFSET;
        wram[pc0 + 5..pc0 + 7].copy_from_slice(&140u16.to_le_bytes()); // max_hp
        wram[pc0 + 9..pc0 + 11].copy_from_slice(&18u16.to_le_bytes()); // max_mp
        wram[pc0 + 11] = 15; // power
        wram[pc0 + 12] = 14; // defense
        wram[pc0 + 13] = 12; // speed
        wram[pc0 + 14] = 9; // magic
        wram[pc0 + 17] = 6; // magic_defense
        wram[pc0 + 18] = 6; // level
        wram[pc0 + 19..pc0 + 22].copy_from_slice(&450u32.to_le_bytes()[..3]);
        wram
    }

    #[test]
    fn parses_wram_and_sram_checkpoints_and_detects_divergences() {
        let wram = synthetic_wram();
        let og = parse_wram_checkpoint("era_01_castle", &wram).expect("parse wram");
        assert_eq!(og.map_id.as_deref(), Some("loc_003"));
        assert_eq!(og.storyline, Some(0x1E));
        assert_eq!(og.gold, Some(1250));
        assert_eq!(og.party, vec!["pc_0", "pc_1"]);
        assert_eq!(og.flags.get("rom_7f0020_b2"), Some(&true));
        assert_eq!(og.vars.get("rom_7f0000"), Some(&0x1E));
        let pc0 = &og.characters["pc_0"];
        assert_eq!(pc0.level, Some(6));
        assert_eq!(pc0.max_hp, Some(140));
        assert_eq!(pc0.power, Some(15));
        assert_eq!(pc0.exp, Some(450));

        // Exact self-comparison passes cleanly.
        let clean = compare_checkpoints(&og, &og, CheckpointTolerance::default());
        assert!(clean.is_clean(), "{}", clean.format_summary());
        assert!(clean.checks_passed >= 14);

        // Perturbing Pendulum snapshot must surface every divergence.
        let mut drifted = og.clone();
        drifted.map_id = Some("loc_004".to_string());
        drifted.storyline = Some(0x18);
        drifted.gold = Some(999);
        drifted.flags.insert("rom_7f0020_b2".to_string(), false);
        drifted.characters.get_mut("pc_0").unwrap().max_hp = Some(135);
        let failed = compare_checkpoints(&og, &drifted, CheckpointTolerance::default());
        assert!(!failed.is_clean());
        assert!(
            failed
                .divergences
                .iter()
                .any(|d| matches!(d, CheckpointDivergence::MapId { .. }))
        );
        assert!(
            failed
                .divergences
                .iter()
                .any(|d| matches!(d, CheckpointDivergence::Storyline { .. }))
        );
        assert!(
            failed
                .divergences
                .iter()
                .any(|d| matches!(d, CheckpointDivergence::Gold { .. }))
        );
        assert!(
            failed
                .divergences
                .iter()
                .any(|d| matches!(d, CheckpointDivergence::StoryFlag { .. }))
        );
        assert!(failed.divergences.iter().any(|d| matches!(
            d,
            CheckpointDivergence::CharacterField {
                field: "max_hp",
                ..
            }
        )));

        // SRAM slot 1 roundtrip with overworld location 0x01F2 -> ow_02.
        let mut sram = vec![0u8; SRAM_DUMP_SIZE];
        let slot1 = SRAM_SLOT_STRIDE;
        sram[slot1 + SRAM_LOCATION_OFFSET..slot1 + SRAM_LOCATION_OFFSET + 2]
            .copy_from_slice(&0x01F2u16.to_le_bytes());
        sram[slot1 + SRAM_STORY_FLAGS_OFFSET] = 0x60;
        sram[slot1 + SRAM_PARTY_OFFSET] = 2;
        sram[slot1 + SRAM_PARTY_OFFSET + 1] = 0xFF;
        sram[slot1 + SRAM_PARTY_OFFSET + 2] = 0xFF;
        let sram_cp = parse_sram_slot_checkpoint("era_02_overworld", &sram, 1).expect("parse sram");
        assert_eq!(sram_cp.map_id.as_deref(), Some("ow_02"));
        assert_eq!(sram_cp.storyline, Some(0x60));
        assert_eq!(sram_cp.party, vec!["pc_2"]);
        assert!(parse_sram_slot_checkpoint("bad", &sram, 3).is_err());
        assert!(parse_wram_checkpoint("short", &[0u8; 16]).is_err());
    }
}
