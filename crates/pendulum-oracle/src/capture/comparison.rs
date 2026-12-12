//! Compare every sample in a sealed recording, keeping raw values private.
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

use pendulum_core::{ContentStack, InputFrame, SaveData, WorldSim};

use super::{Run, invalid, read_file, verified};
use crate::checkpoint::compare_cartridge;
use crate::{
    CheckpointDivergence as Difference, CheckpointReport, CheckpointTolerance, JOY_A, JOY_B,
    JOY_DOWN, JOY_LEFT, JOY_RIGHT, JOY_UP, checkpoint_from_save_data, checkpoint_from_world_sim,
    parse_wram_checkpoint,
};

/// Raw values and checkpoint names are intentionally excluded from the summary.
pub struct Comparison {
    reports: Vec<CheckpointReport>,
    unsupported: Option<u64>,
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
        let status = if self.is_clean() { "PASS" } else { "FAIL" };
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
// k to k+1 with pad k. Holding a direction repeats, A and B are edges.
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
        }
    }
}

// Skip the pre-entry prefix by run, retaining the button state just before
// the anchor. The same iterator spans all checkpoints, including held inputs.
fn pads_from(runs: &[Run], first: u64) -> (Controller, impl Iterator<Item = u16> + '_) {
    let mut controller = Controller::default();
    let mut skip = first - 1;
    let mut remaining = runs;
    while skip > 0 {
        let run = &remaining[0];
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
    (controller, pads)
}

/// A states directory supplies independently aligned native snapshots.
/// Without one, probe the simulation from its own entry with the tape's inputs.
pub fn compare(
    tape: &Path,
    dir: &Path,
    states: Option<&Path>,
    packs: &[PathBuf],
) -> io::Result<Comparison> {
    let (plan, manifest) = verified(tape, dir).map_err(|_| {
        invalid("cannot verify recording; check the tape, manifest, seal and artifacts")
    })?;
    let db = ContentStack::mount(packs)
        .and_then(|stack| stack.load_database())
        .map_err(|_| invalid("cannot load native pack stack"))?;
    let mut reports = Vec::new();
    let mut compare_point = |point: &super::Sample, native| -> io::Result<()> {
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
    let unsupported = if let Some(folder) = states {
        // Do not run entry scripts or restore a save. Either can change the
        // state under test.
        for (index, point) in manifest.checkpoints.iter().enumerate() {
            let bytes = read_file(folder, &format!("{}.json", point.name), None).map_err(|_| {
                invalid(format!(
                    "missing or unreadable native state at point {}",
                    index + 1
                ))
            })?;
            let save: SaveData = serde_json::from_slice(&bytes)
                .map_err(|_| invalid(format!("invalid native state at point {}", index + 1)))?;
            if save.pack_ids != db.pack_ids {
                return Err(invalid(format!(
                    "native pack stack mismatch at point {}",
                    index + 1
                )));
            }
            compare_point(point, checkpoint_from_save_data("native", &save, &db))?;
        }
        None
    } else {
        let mut frame = manifest.checkpoints[0].frame;
        let (mut controller, mut pads) = pads_from(&plan.tape.runs, frame);
        let mut sim = WorldSim::new(db).map_err(|_| invalid("cannot start native simulation"))?;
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
        let (mut controller, pads) = pads_from(&runs, 10);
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
        };
        assert!(!report.is_clean());
    }
}
