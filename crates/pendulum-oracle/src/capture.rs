//! Private reference runs. The record command leaves cartridge access to the driver.
//! Verification requires the original tape and the sealed recording.
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use kit_oracle::sha256 as digest;
use pendulum_importer::US_V1_SHA256;
use schemars::{JsonSchema, schema_for};
use serde::Deserialize;

use crate::{JOY_DOWN, JOY_LEFT, JOY_RIGHT, JOY_UP, SRAM_DUMP_SIZE, WRAM_DUMP_SIZE};

pub mod client;
pub mod comparison;
pub mod frames;

const CLOCK: &str = "1-based FrameRendered, input held until return";
const MANIFEST: &str = "manifest.json";
const SEAL: &str = "manifest.sha256";

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Schema {
    Tape,
    Manifest,
    FrameReceipts,
    Client,
    NativeRoute,
}

impl Schema {
    pub fn schema(self) -> schemars::Schema {
        match self {
            Self::Tape => schema_for!(Tape),
            Self::Manifest => schema_for!(Manifest),
            Self::FrameReceipts => schema_for!(frames::FrameReceipts),
            Self::Client => schema_for!(client::Manifest),
            Self::NativeRoute => schema_for!(client::schedule::Route),
        }
    }
}

/// A fresh boot with a fixed power-on RAM seed. Runs are consecutive.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Tape {
    #[schemars(range(min = 1, max = 1))]
    version: u32,
    seed: u64,
    #[schemars(length(min = 1))]
    runs: Vec<Run>,
    #[schemars(length(min = 1))]
    checkpoints: Vec<Point>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Run {
    #[schemars(range(min = 1))]
    frames: u64,
    /// Player one. Bits 0 through 11 are R L X A Right Left Down Up Start Select Y B.
    #[schemars(range(max = 4095))]
    pad: u16,
}

impl Run {
    fn end(&self, frames: u64) -> io::Result<u64> {
        let buttons = self.pad << 4;
        if self.frames == 0
            || self.pad > 4095
            || [JOY_LEFT | JOY_RIGHT, JOY_UP | JOY_DOWN]
                .iter()
                .any(|&axis| buttons & axis == axis)
        {
            return Err(invalid("invalid run length or controller mask"));
        }
        frames
            .checked_add(self.frames)
            .ok_or_else(|| invalid("frame count overflow"))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Point {
    /// One-based frame number, strictly increasing.
    #[schemars(range(min = 1))]
    frame: u64,
    #[schemars(regex(pattern = r"^[a-zA-Z0-9_-]{1,64}$"))]
    name: String,
}

/// A validated controller tape. Capture tools share the recorder's input
/// validation without access to the private checkpoint names.
pub struct Plan {
    tape: Tape,
    digest: String,
    frames: u64,
    pads: Vec<u16>,
}

impl Plan {
    pub fn read(path: &Path) -> io::Result<Self> {
        Self::parse(&fs::read(path)?)
    }

    pub fn tape_sha256(&self) -> &str {
        &self.digest
    }

    /// The reference emulator's power-on RAM seed.
    pub fn seed(&self) -> u64 {
        self.tape.seed
    }

    pub fn checkpoints(&self) -> impl ExactSizeIterator<Item = u64> + '_ {
        self.tape.checkpoints.iter().map(|point| point.frame)
    }

    fn parse(bytes: &[u8]) -> io::Result<Self> {
        let tape: Tape = serde_json::from_slice(bytes).map_err(|e| {
            invalid(format!(
                "invalid tape at line {}, column {}",
                e.line(),
                e.column()
            ))
        })?;
        if tape.version != 1 || tape.checkpoints.is_empty() {
            return Err(invalid("expected a v1 tape with checkpoints"));
        }
        let mut names = HashSet::new();
        let mut previous = 0;
        for point in &tape.checkpoints {
            if point.frame <= previous
                || !(1..=64).contains(&point.name.len())
                || !point
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                || !names.insert(point.name.to_ascii_lowercase())
            {
                return Err(invalid(
                    "expected increasing frames and unique, safe checkpoint names",
                ));
            }
            previous = point.frame;
        }
        // Advance the clock by runs, without expanding a potentially long tape.
        let mut frames = 0u64;
        let mut pads = Vec::new();
        let mut points = tape.checkpoints.iter().peekable();
        for run in &tape.runs {
            frames = run.end(frames)?;
            while points.next_if(|p| p.frame <= frames).is_some() {
                pads.push(run.pad);
            }
        }
        if points.next().is_some() {
            return Err(invalid("checkpoint after end of tape"));
        }
        Ok(Self {
            tape,
            digest: digest(bytes),
            frames,
            pads,
        })
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[schemars(range(min = 1, max = 1))]
    version: u32,
    seed: u64,
    #[schemars(extend("const" = CLOCK))]
    clock: String,
    #[schemars(extend("const" = "RGB24"))]
    format: String,
    #[schemars(range(min = 1))]
    frames: u64,
    #[schemars(extend("const" = US_V1_SHA256))]
    rom_sha256: String,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    tape_sha256: String,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    lock_sha256: String,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    driver_sha256: String,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    source_sha256: String,
    #[schemars(length(min = 1))]
    rustc: String,
    #[schemars(regex(pattern = r"^[0-9a-f]{40}$"))]
    jgenesis: String,
    #[schemars(length(min = 1))]
    checkpoints: Vec<Sample>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Sample {
    #[schemars(range(min = 1))]
    frame: u64,
    #[schemars(regex(pattern = r"^[a-zA-Z0-9_-]{1,64}$"))]
    name: String,
    #[schemars(range(max = 4095))]
    pad: u16,
    #[schemars(extend("enum" = [256, 512]))]
    width: usize,
    #[schemars(extend("enum" = [224, 239, 448, 478]))]
    height: usize,
    /// WRAM, live SRAM, then the full frame in row-major RGB24.
    files: [Artifact; 3],
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Artifact {
    path: String,
    size: usize,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    sha256: String,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn read_file(dir: &Path, name: &str, expected: Option<usize>) -> io::Result<Vec<u8>> {
    let path = dir.join(name);
    let meta = path
        .symlink_metadata()
        .map_err(|_| invalid(format!("cannot inspect {name}")))?;
    if !meta.is_file() || expected.is_some_and(|n| meta.len() != n as u64) {
        return Err(invalid(format!("wrong type or size for {name}")));
    }
    fs::read(path).map_err(|_| invalid(format!("cannot read {name}")))
}

impl Artifact {
    // Called only after checking path and size against the tape and format.
    fn checked_bytes(&self, dir: &Path) -> io::Result<Vec<u8>> {
        let bytes = read_file(dir, &self.path, Some(self.size))?;
        if bytes.len() != self.size || digest(&bytes) != self.sha256 {
            return Err(invalid(format!("SHA-256 mismatch for {}", self.path)));
        }
        Ok(bytes)
    }
}

impl Manifest {
    fn check(&self, dir: &Path, plan: &Plan, driver: Option<&str>) -> io::Result<()> {
        if self.version != 1
            || self.clock != CLOCK
            || self.format != "RGB24"
            || self.frames != plan.frames
            || self.seed != plan.tape.seed
            || self.tape_sha256 != plan.digest
            || self.checkpoints.len() != plan.tape.checkpoints.len()
        {
            return Err(invalid(
                "manifest does not match v1 capture settings or input tape",
            ));
        }
        if self.rom_sha256 != US_V1_SHA256
            || !hex(&self.jgenesis, 40)
            || self.rustc.trim().is_empty()
            || [&self.source_sha256, &self.driver_sha256, &self.lock_sha256]
                .iter()
                .any(|s| !hex(s, 64))
            || driver.is_some_and(|hash| self.driver_sha256 != hash)
        {
            return Err(invalid("unverified cartridge or driver identity"));
        }
        for ((sample, point), pad) in self
            .checkpoints
            .iter()
            .zip(&plan.tape.checkpoints)
            .zip(&plan.pads)
        {
            if sample.frame != point.frame
                || sample.name != point.name
                || sample.pad != *pad
                || !matches!(sample.width, 256 | 512)
                || !matches!(sample.height, 224 | 239 | 448 | 478)
            {
                return Err(invalid(format!(
                    "wrong frame, name, input or dimensions at frame {}",
                    point.frame
                )));
            }
            let sizes = [
                ("wram", WRAM_DUMP_SIZE),
                ("srm", SRAM_DUMP_SIZE),
                ("rgb", sample.width * sample.height * 3),
            ];
            for (file, (ext, size)) in sample.files.iter().zip(sizes) {
                // Never use a path supplied by the manifest for filesystem access.
                let name = format!("{:08}-{}.{ext}", point.frame, point.name);
                if file.path != name || file.size != size {
                    return Err(invalid(format!("expected {name} with {size} bytes")));
                }
                file.checked_bytes(dir)?;
            }
        }
        Ok(())
    }
}

fn check(plan: &Plan, dir: &Path, driver: Option<&str>) -> io::Result<(String, Manifest)> {
    let bytes = read_file(dir, MANIFEST, None)?;
    let manifest: Manifest =
        serde_json::from_slice(&bytes).map_err(|_| invalid("malformed capture manifest"))?;
    manifest.check(dir, plan, driver)?;
    Ok((format!("{}\n", digest(&bytes)), manifest))
}

/// Check the manifest seal, the original tape and all three artifacts of every sample.
pub fn verify(tape: &Path, dir: &Path) -> io::Result<usize> {
    Ok(verified(tape, dir)?.1.checkpoints.len())
}

fn verified(tape: &Path, dir: &Path) -> io::Result<(Plan, Manifest)> {
    let plan = Plan::read(tape)?;
    let (manifest, _) = verified_manifest(&plan, dir)?;
    Ok((plan, manifest))
}

fn verified_manifest(plan: &Plan, dir: &Path) -> io::Result<(Manifest, String)> {
    let seal = read_file(dir, SEAL, Some(65))?;
    let (expected, manifest) = check(plan, dir, None)?;
    if expected.as_bytes() != seal {
        return Err(invalid("manifest SHA-256 mismatch"));
    }
    Ok((manifest, expected.trim_end().to_owned()))
}

/// Run an explicitly selected local driver. A failed or partial run never gets a seal.
pub fn record(driver: &Path, tape: &Path, out: &Path) -> io::Result<usize> {
    let rom = std::env::var_os("SNES_ROM")
        .ok_or_else(|| invalid("set SNES_ROM to a local verified image"))?;
    record_from(driver, tape, out, Path::new(&rom))
}

fn record_from(driver: &Path, tape: &Path, out: &Path, image: &Path) -> io::Result<usize> {
    let plan = Plan::read(tape)?;
    if out.try_exists()? {
        return Err(invalid("recording directory must be new"));
    }
    let driver = driver.canonicalize()?;
    let hash = digest(&fs::read(&driver)?);
    let status = Command::new(driver)
        .env("SNES_ROM", image)
        .arg(tape)
        .arg(out)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(invalid(format!("reference driver failed ({status})")));
    }
    let (seal, _) = check(&plan, out, Some(&hash))?;
    fs::File::create_new(out.join(SEAL))?.write_all(seal.as_bytes())?;
    Ok(plan.pads.len())
}

#[cfg(test)]
mod tests;
