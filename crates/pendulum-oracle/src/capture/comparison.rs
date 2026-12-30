//! Compare every sample in a sealed recording, keeping raw values private.
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

use pendulum_core::sim::{parse_rom_flag_name, parse_rom_var_name, validate_save_for_db};
use pendulum_core::{ContentStack, GameDatabase, InputFrame, SaveData};

use super::{Run, invalid, read_file, verified};
use crate::checkpoint::compare_cartridge;
use crate::{
    CheckpointDivergence as Difference, CheckpointReport, CheckpointTolerance, JOY_A, JOY_B,
    JOY_DOWN, JOY_LEFT, JOY_RIGHT, JOY_UP, checkpoint_from_save_data, checkpoint_from_world_sim,
    parse_wram_checkpoint,
};

pub enum Source<'a> {
    States(&'a Path),
    Client {
        dir: &'a Path,
        route: Option<&'a Path>,
    },
    FromEntry,
}

/// Raw values and checkpoint names are intentionally excluded from the summary.
pub struct Comparison {
    reports: Vec<CheckpointReport>,
    unsupported: Option<u64>,
    named_keys: usize,
}

impl Comparison {
    pub fn is_clean(&self) -> bool {
        self.unsupported.unwrap_or(0) == 0 && self.reports.iter().all(CheckpointReport::is_clean)
    }

    pub fn summary(&self) -> String {
        let mut out = String::new();
        if let Some(count) = self.unsupported {
            writeln!(
                out,
                "Entry diagnostic, {count} ticks with unsupported buttons"
            )
            .unwrap();
        } else {
            out.push_str("Native snapshots\n");
        }
        if self.named_keys != 0 {
            writeln!(
                out,
                "{} non-cartridge keys outside comparison across samples",
                self.named_keys
            )
            .unwrap();
        }
        let mut failed = 0;
        for (index, report) in self.reports.iter().enumerate() {
            let mut fields = BTreeMap::new();
            write!(out, "Point {}: {} matched", index + 1, report.checks_passed).unwrap();
            for (position, diff) in report.divergences.iter().enumerate() {
                let field = match diff {
                    Difference::MapId { .. } => "map",
                    Difference::Storyline { .. } => "storyline",
                    Difference::Gold { .. } => "gold",
                    Difference::Party { .. } => "party",
                    Difference::StoryFlag { .. } => "story_bit",
                    Difference::StoryVar { .. } => "story_byte",
                    Difference::MissingCharacter { .. } => "missing_character",
                    Difference::UnexpectedCharacter { .. } => "extra_character",
                    Difference::UnprojectedStory => "unprojected_story",
                    Difference::CharacterField { field, .. } => *field,
                };
                if position == 0 {
                    write!(out, ", first={field}").unwrap();
                }
                *fields.entry(field).or_insert(0usize) += 1;
            }
            for (field, count) in fields {
                write!(out, ", {field}={count}").unwrap();
            }
            out.push('\n');
            failed += usize::from(!report.is_clean());
        }
        let status = match (self.unsupported, self.is_clean()) {
            (None, true) => "PASS",
            (Some(_), true) => "DIAGNOSTIC MATCH",
            (Some(1..), false) => "DIAGNOSTIC FAIL (unsupported input)",
            (Some(0), false) => "DIAGNOSTIC FAIL",
            (None, false) => "FAIL",
        };
        write!(
            out,
            "{status}: {failed}/{} points differ at zero tolerance",
            self.reports.len()
        )
        .unwrap();
        out
    }
}

// Frame k is sampled before automatic joypad reading. Advance from sample
// k to k+1 with pad k+1. Holding a direction repeats, A and B are edges.
#[derive(Default)]
struct Controller {
    previous: u16,
    unsupported: u64,
}

impl Controller {
    fn input(&mut self, mask: u16) -> InputFrame {
        let pad = mask << 4;
        let pressed = pad & !self.previous;
        self.previous = pad;
        if pad & !(JOY_LEFT | JOY_RIGHT | JOY_UP | JOY_DOWN | JOY_A | JOY_B) != 0 {
            self.unsupported += 1;
        }
        InputFrame {
            move_x: i8::from(pad & JOY_RIGHT != 0) - i8::from(pad & JOY_LEFT != 0),
            move_y: i8::from(pad & JOY_DOWN != 0) - i8::from(pad & JOY_UP != 0),
            confirm_pressed: pressed & JOY_A != 0,
            cancel_pressed: pressed & JOY_B != 0,
            confirm_held: pad & JOY_A != 0,
            cancel_held: pad & JOY_B != 0,
            ..InputFrame::default()
        }
    }
}

// The driver switches to the next pad immediately after FrameRendered.
// Seed edge detection from the anchor itself and replay (first, last].
// An anchor on the final frame is valid and leaves no input to consume.
fn pads_after(
    runs: &[Run],
    first: u64,
) -> io::Result<(Controller, impl Iterator<Item = u16> + '_)> {
    let mut controller = Controller::default();
    if first == 0 {
        return Err(invalid("invalid starting frame"));
    }
    let mut skip = first;
    let mut remaining = runs;
    while skip > 0 {
        let run = remaining
            .first()
            .ok_or_else(|| invalid("starting frame outside tape"))?;
        controller.previous = run.pad << 4;
        if skip < run.frames {
            break;
        }
        skip -= run.frames;
        remaining = &remaining[1..];
    }
    let pads = remaining.iter().flat_map(move |run| {
        let start = std::mem::take(&mut skip);
        (start..run.frames).map(|_| run.pad)
    });
    Ok((controller, pads))
}

impl super::Plan {
    /// Union of the controller bits from the first checkpoint through the
    /// last, both inclusive. Validate bindings in time proportional to the
    /// number of runs, even if one of them spans billions of frames.
    pub fn entry_buttons(&self) -> u16 {
        let start = self.tape.checkpoints[0].frame;
        let end = self.tape.checkpoints.last().expect("nonempty plan").frame;
        let mut last = 0;
        let mut buttons = 0;
        for run in &self.tape.runs {
            last += run.frames; // Plan::parse checked the total.
            if last >= start {
                buttons |= run.pad << 4;
            }
            if last >= end {
                break;
            }
        }
        buttons
    }

    /// The pad held at the first sample, followed by one pad per input
    /// step through the last sample, in the same JOY_* bit positions as
    /// the bus. The initial pad seeds edge detection without a step.
    /// The caller still has to establish the client's clock alignment.
    pub fn entry_pads(&self) -> io::Result<(u16, impl Iterator<Item = u16> + '_)> {
        let start = self.tape.checkpoints[0].frame;
        let end = self.tape.checkpoints.last().expect("nonempty plan").frame;
        let (controller, pads) = pads_after(&self.tape.runs, start)?;
        Ok((
            controller.previous,
            (start..end).zip(pads).map(|(_, mask)| mask << 4),
        ))
    }
}

pub(super) fn snapshot(bytes: &[u8]) -> Option<SaveData> {
    // Older player saves can default these fields. A comparison snapshot
    // must supply them. SaveData intentionally omits an empty vars map.
    let json: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    for field in ["gold", "party", "party_vitals"] {
        json.get(field)?;
    }
    serde_json::from_slice(bytes).ok()
}

fn validate_state(save: SaveData, db: &GameDatabase) -> Option<SaveData> {
    validate_save_for_db(&save, db).ok()?;
    (save.pack_ids == db.pack_ids).then_some(save)
}

/// Compare native snapshots or probe the simulation from its own entry.
pub fn compare(
    tape: &Path,
    dir: &Path,
    source: Source<'_>,
    packs: &[PathBuf],
) -> io::Result<Comparison> {
    let (plan, manifest) = verified(tape, dir).map_err(|_| {
        invalid("cannot verify recording; check the tape, manifest, seal and artifacts")
    })?;
    let stack = ContentStack::mount(packs).map_err(|_| invalid("cannot load native pack stack"))?;
    let db = stack
        .load_database()
        .map_err(|_| invalid("cannot load native pack stack"))?;
    let mut reports = Vec::new();
    let mut named_keys = 0;
    let mut compare_point =
        |point: &super::Sample, native: crate::CheckpointSnapshot| -> io::Result<()> {
            named_keys += native
                .vars
                .keys()
                .filter(|k| parse_rom_var_name(k).is_none())
                .count()
                + native
                    .flags
                    .keys()
                    .filter(|k| parse_rom_flag_name(k).is_none())
                    .count();
            // Check the bytes we actually decode even if files changed since verification.
            let wram = point.files[0]
                .checked_bytes(dir)
                .map_err(|_| invalid("recorded WRAM changed"))?;
            let reference = parse_wram_checkpoint("reference", &wram).map_err(io::Error::other)?;
            reports.push(compare_cartridge(
                reference,
                &native,
                CheckpointTolerance::default(),
            ));
            Ok(())
        };
    let unsupported = if let Source::Client { dir: folder, route } = source {
        let snapshots = super::client::states(&plan, folder, packs, route)?;
        for (index, (point, state)) in manifest.checkpoints.iter().zip(snapshots).enumerate() {
            let save = validate_state(state, &db).ok_or_else(|| {
                invalid(format!(
                    "invalid or incompatible client state at point {}",
                    index + 1
                ))
            })?;
            compare_point(point, checkpoint_from_save_data("native", &save, &db))?;
        }
        None
    } else if let Source::States(folder) = source {
        // Do not run entry scripts or restore a save. Either can change the
        // state under test.
        for (index, point) in manifest.checkpoints.iter().enumerate() {
            let bytes = read_file(folder, &format!("{}.json", point.name), None).map_err(|_| {
                invalid(format!(
                    "missing or unreadable native state at point {}",
                    index + 1
                ))
            })?;
            let save = snapshot(&bytes)
                .and_then(|save| validate_state(save, &db))
                .ok_or_else(|| {
                    invalid(format!(
                        "invalid or incompatible native state at point {}",
                        index + 1
                    ))
                })?;
            compare_point(point, checkpoint_from_save_data("native", &save, &db))?;
        }
        None
    } else {
        let mut frame = manifest.checkpoints[0].frame;
        let (mut controller, mut pads) = pads_after(&plan.tape.runs, frame)?;
        let mut sim = stack
            .boot_world_sim(db)
            .map_err(|_| invalid("cannot start native simulation"))?;
        for point in &manifest.checkpoints {
            for _ in frame..point.frame {
                let pad = pads
                    .next()
                    .ok_or_else(|| invalid("tape ended before checkpoint"))?;
                sim.tick(controller.input(pad));
            }
            frame = point.frame;
            compare_point(point, checkpoint_from_world_sim("native", &sim))?;
        }
        Some(controller.unsupported)
    };
    Ok(Comparison {
        reports,
        unsupported,
        named_keys,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_actions_cross_the_anchor_and_sample_boundaries_without_repeating() {
        let runs = [
            Run {
                frames: 10,
                pad: JOY_A >> 4,
            },
            Run { frames: 1, pad: 0 },
            Run {
                frames: 2,
                pad: (JOY_B | JOY_RIGHT) >> 4,
            },
            Run {
                frames: 1,
                pad: crate::JOY_X >> 4,
            },
        ];
        assert!(pads_after(&runs, 0).is_err());
        assert!(pads_after(&runs, 15).is_err());
        let (_, mut end) = pads_after(&runs, 14).unwrap();
        assert_eq!(end.next(), None);
        let (mut controller, pads) = pads_after(&runs, 9).unwrap();
        let inputs: Vec<_> = pads.map(|pad| controller.input(pad)).collect();
        assert_eq!(inputs.len(), 5);
        assert!(!inputs[0].confirm_pressed);
        assert!(inputs[2].cancel_pressed);
        assert!(!inputs[3].cancel_pressed);
        assert_eq!((inputs[2].move_x, inputs[3].move_x), (1, 1));
        assert_eq!(controller.unsupported, 1);
        let report = Comparison {
            reports: vec![],
            unsupported: Some(controller.unsupported),
            named_keys: 0,
        };
        assert!(!report.is_clean());
        assert!(
            report
                .summary()
                .contains("DIAGNOSTIC FAIL (unsupported input)")
        );
    }

    #[test]
    fn a_sample_at_a_run_boundary_seeds_edges_and_consumes_the_next_pad() {
        let runs = [
            Run {
                frames: 1,
                pad: (JOY_A | crate::JOY_X) >> 4,
            },
            Run {
                frames: 1,
                pad: (JOY_A | JOY_RIGHT) >> 4,
            },
            Run {
                frames: 1,
                pad: JOY_B >> 4,
            },
        ];
        let (mut controller, mut pads) = pads_after(&runs, 1).unwrap();
        let held = controller.input(pads.next().unwrap());
        assert_eq!(held.move_x, 1);
        assert!(!held.confirm_pressed);
        assert_eq!(controller.unsupported, 0);
        let pressed = controller.input(pads.next().unwrap());
        assert!(pressed.cancel_pressed);
        assert_eq!(pads.next(), None);
    }

    #[test]
    fn snapshot_requires_explicit_fields_and_valid_database_ids() {
        let (sim, _) = crate::build_synthetic_world_sim();
        let save = sim.to_save_data();
        let original = serde_json::to_value(&save).unwrap();
        let accepts = |json: &serde_json::Value| {
            snapshot(&serde_json::to_vec(json).unwrap())
                .and_then(|state| validate_state(state, sim.db()))
                .is_some()
        };
        assert!(accepts(&original));
        for field in ["gold", "party", "party_vitals"] {
            let mut partial = original.clone();
            partial.as_object_mut().unwrap().remove(field);
            assert!(!accepts(&partial));
        }
        let mut invalid = original.clone();
        invalid["map_id"] = "missing".into();
        assert!(!accepts(&invalid));
        let mut invalid = original.clone();
        invalid["party_vitals"]["unknown"] = original["party_vitals"]["pc_0"].clone();
        assert!(!accepts(&invalid));
    }
}
