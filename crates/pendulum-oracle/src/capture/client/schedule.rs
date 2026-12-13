//! An input schedule is either the original tape from the entry sample
//! or a separate native route. The two clocks never substitute for each
//! other. The verifier derives the complete schedule from the caller's
//! files before it reads any samples.
use std::fs;
use std::io;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::super::{Plan, Run, digest, invalid};
use super::Sample;

/// A route pairs each checkpoint, in tape order, with the cumulative
/// count of native fixed updates. A world tick may pause during a menu.
/// The input file stays outside the capture, like the reference tape.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(in crate::capture) struct Route {
    #[schemars(range(min = 1, max = 1))]
    version: u8,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    tape_sha256: String,
    /// One-based input runs. Each frame is one fixed client update.
    runs: Vec<Run>,
    /// Nondecreasing. Zero is the freshly booted client.
    #[schemars(length(min = 1))]
    updates: Vec<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) enum Clock {
    // Preserve the serialized clock of all v1 entry captures.
    #[serde(rename = "entry at tick zero, one fixed update per subsequent pad")]
    Entry,
    #[serde(rename = "native_route")]
    Route {
        #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
        route_sha256: String,
        #[schemars(length(min = 1))]
        updates: Vec<u64>,
    },
}

/// A checked stream and its boundaries, shared by readback and verification.
pub struct Schedule<'a> {
    pub(super) plan: &'a Plan,
    pub(super) clock: Clock,
    runs: Vec<Run>,
}

impl<'a> Schedule<'a> {
    pub fn new(plan: &'a Plan, route: Option<&Path>) -> io::Result<Self> {
        let Some(path) = route else {
            return Ok(Self {
                plan,
                clock: Clock::Entry,
                runs: Vec::new(),
            });
        };
        let bytes = fs::read(path)?;
        let route: Route = serde_json::from_slice(&bytes).map_err(|e| {
            invalid(format!(
                "invalid native route at line {}, column {}",
                e.line(),
                e.column()
            ))
        })?;
        if route.version != 1 || route.tape_sha256 != plan.tape_sha256() {
            return Err(invalid("expected a v1 native route for this tape"));
        }
        let total = route.runs.iter().try_fold(0_u64, |n, run| {
            let end = run.end(n)?;
            if run.pad << 4 & (crate::JOY_Y | crate::JOY_SELECT) != 0 {
                return Err(invalid("unsupported native route buttons"));
            }
            Ok(end)
        })?;
        let updates = route.updates;
        if updates.len() != plan.checkpoints().len()
            || !updates.is_sorted()
            || updates.last() != Some(&total)
        {
            return Err(invalid(
                "expected one ordered update per checkpoint, ending with the last input",
            ));
        }
        Ok(Self {
            plan,
            clock: Clock::Route {
                route_sha256: digest(&bytes),
                updates,
            },
            runs: route.runs,
        })
    }

    /// Checkpoint frame on the cartridge and number of client updates.
    pub fn points(&self) -> impl ExactSizeIterator<Item = (u64, u64)> + '_ {
        let start = self.plan.tape.checkpoints[0].frame;
        self.plan.checkpoints().enumerate().map(move |(i, frame)| {
            let n = match &self.clock {
                Clock::Entry => frame - start,
                Clock::Route { updates, .. } => updates[i],
            };
            (frame, n)
        })
    }

    /// The starting pad and subsequent updates, without expanding holds.
    /// A separate route starts from boot, with no carried presses.
    pub fn pads(&self) -> io::Result<(u16, Box<dyn Iterator<Item = u16> + '_>)> {
        match self.clock {
            Clock::Entry => {
                let (initial, updates) = self.plan.entry_pads()?;
                Ok((initial, Box::new(updates)))
            }
            Clock::Route { .. } => Ok((
                0,
                Box::new(
                    self.runs
                        .iter()
                        .flat_map(|run| (0..run.frames).map(|_| run.pad << 4)),
                ),
            )),
        }
    }

    pub fn buttons(&self) -> u16 {
        match self.clock {
            Clock::Entry => self.plan.entry_buttons(),
            Clock::Route { .. } => self.runs.iter().fold(0, |mask, run| mask | (run.pad << 4)),
        }
    }

    /// A menu can pause ticks but no input update advances more than one.
    /// Coincident samples must describe the very same state and picture.
    pub(super) fn check_step(
        &self,
        index: usize,
        previous: Option<&Sample>,
        sample: &Sample,
    ) -> io::Result<()> {
        let point = self
            .plan
            .tape
            .checkpoints
            .get(index)
            .ok_or_else(|| invalid("unexpected client sample"))?;
        let frame = point.frame;
        if sample.image.frame() != frame {
            return Err(invalid("unexpected client sample"));
        }
        let (prior_tick, steps) = match (&self.clock, previous) {
            (Clock::Entry, None) => (0, 0),
            (Clock::Entry, Some(p)) => (p.tick, frame - p.image.frame()),
            (Clock::Route { updates, .. }, None) => (0, updates[index]),
            (Clock::Route { updates, .. }, Some(p)) => {
                (p.tick, updates[index] - updates[index - 1])
            }
        };
        if !sample
            .tick
            .checked_sub(prior_tick)
            .is_some_and(|dt| dt <= steps)
        {
            return Err(invalid(format!("invalid client tick at frame {frame}")));
        }
        if steps == 0
            && let Some(p) = previous
            && (p.state_sha256 != sample.state_sha256 || p.image.sha256() != sample.image.sha256())
        {
            return Err(invalid(format!(
                "client capture changed without an update at frame {frame}"
            )));
        }
        Ok(())
    }
}
