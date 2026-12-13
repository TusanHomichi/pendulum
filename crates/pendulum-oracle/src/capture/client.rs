//! Native display captures from entry or an independently supplied native route.
//! The tape sample and the live simulation tick are separate observations.
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use kit_oracle::{FrameReceipt, Rgb24};
use kit_pack::{DirectorySource, PackSource};
use pendulum_core::SaveData;
use pendulum_core::viewport::{SNES_LOGICAL_HEIGHT, SNES_LOGICAL_WIDTH};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::frames::Comparison;
use super::{Plan, digest, hex, invalid, read_file, verified_manifest};

const MANIFEST: &str = "client.json";
const SEAL: &str = "client.sha256";
pub(super) mod schedule;
use schedule::Clock;
pub use schedule::Schedule;
const WIDTH: usize = SNES_LOGICAL_WIDTH as usize;
const HEIGHT: usize = SNES_LOGICAL_HEIGHT as usize;

// Use the same sorted, pack-relative file set as the loader. Neither
// absolute paths nor modification times form part of a pack's identity.
fn pack_hash(source: &impl PackSource) -> io::Result<String> {
    let mut files = Vec::new();
    for path in source
        .list()
        .map_err(|_| invalid("cannot list mounted pack"))?
    {
        files.push((
            path.to_string(),
            digest(
                &source
                    .read(&path)
                    .map_err(|_| invalid("cannot read mounted pack file"))?,
            ),
        ));
    }
    Ok(digest(&serde_json::to_vec(&files)?))
}

/// Hash each mounted file set independently, in load order.
pub fn pack_hashes(packs: &[PathBuf]) -> io::Result<Vec<String>> {
    packs
        .iter()
        .map(|dir| pack_hash(&DirectorySource::new(dir)))
        .collect()
}

const fn default_status_banner() -> bool {
    true
}

/// Renderer and input provenance. Store hashes instead of local paths.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Producer {
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub binary_sha256: String,
    #[schemars(length(min = 1), inner(regex(pattern = r"^[0-9a-f]{64}$")))]
    pub pack_sha256: Vec<String>,
    #[schemars(length(min = 1))]
    pub adapter: String,
    #[schemars(length(min = 1))]
    pub backend: String,
    #[schemars(length(min = 1))]
    pub device_type: String,
    pub driver: String,
    pub driver_info: String,
    /// Whether the top-left desktop status banner overlay was enabled.
    #[serde(default = "default_status_banner")]
    pub status_banner: bool,
}

impl Producer {
    fn validate(&self) -> io::Result<()> {
        if !hex(&self.binary_sha256, 64)
            || self.pack_sha256.is_empty()
            || !self.pack_sha256.iter().all(|d| hex(d, 64))
            || self.adapter.is_empty()
            || self.backend.is_empty()
            || self.device_type.is_empty()
        {
            return Err(invalid("incomplete client provenance"));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    #[schemars(range(min = 1, max = 1))]
    version: u8,
    clock: Clock,
    #[schemars(extend("const" = "RGB24"))]
    format: String,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    tape_sha256: String,
    reference_seed: u64,
    producer: Producer,
    #[schemars(length(min = 1))]
    samples: Vec<Sample>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Sample {
    tick: u64,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    state_sha256: String,
    #[schemars(extend("allOf" = [{"properties": {"width": {"const": WIDTH}, "height": {"const": HEIGHT}}}]))]
    image: FrameReceipt,
}

fn filename(frame: u64) -> String {
    format!("{frame:08}.rgb")
}

fn state_name(frame: u64) -> String {
    format!("{frame:08}.state.json")
}

fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

/// Own a fresh directory. Only a complete, verified run receives a seal.
pub struct Writer<'a> {
    schedule: &'a Schedule<'a>,
    dir: &'a Path,
    samples: Vec<Sample>,
}

impl<'a> Writer<'a> {
    pub fn create(schedule: &'a Schedule<'a>, dir: &'a Path) -> io::Result<Self> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
        Ok(Self {
            dir,
            schedule,
            samples: Vec::new(),
        })
    }

    /// Bind the visible frame to the complete live state at this input
    /// boundary. A portable slot can omit unrecruited characters.
    pub fn sample(&mut self, frame: u64, state: &SaveData, rgb: &[u8]) -> io::Result<()> {
        let tick = state.tick;
        let image = Rgb24::new(WIDTH, HEIGHT, rgb)
            .and_then(|image| FrameReceipt::capture(frame, image))
            .map_err(|e| invalid(e.to_string()))?;
        let bytes = serde_json::to_vec(state)?;
        let sample = Sample {
            tick,
            image,
            state_sha256: digest(&bytes),
        };
        self.schedule
            .check_step(self.samples.len(), self.samples.last(), &sample)?;
        write_new(&self.dir.join(filename(frame)), rgb)?;
        write_new(&self.dir.join(state_name(frame)), &bytes)?;
        self.samples.push(sample);
        Ok(())
    }

    pub fn finish(self, producer: Producer) -> io::Result<()> {
        producer.validate()?;
        let data = Manifest {
            version: 1,
            clock: self.schedule.clock.clone(),
            format: "RGB24".into(),
            tape_sha256: self.schedule.plan.digest.clone(),
            reference_seed: self.schedule.plan.seed(),
            producer,
            samples: self.samples,
        };
        data.check(self.schedule, self.dir)?;
        let mut bytes = serde_json::to_vec_pretty(&data)?;
        bytes.push(b'\n');
        write_new(&self.dir.join(MANIFEST), &bytes)?;
        write_new(
            &self.dir.join(SEAL),
            format!("{}\n", digest(&bytes)).as_bytes(),
        )
    }
}

impl Sample {
    fn state(&self, dir: &Path, frame: u64) -> io::Result<SaveData> {
        let bytes = read_file(dir, &state_name(frame), None)?;
        if digest(&bytes) != self.state_sha256 {
            return Err(invalid(format!(
                "client state hash mismatch at frame {frame}"
            )));
        }
        super::comparison::snapshot(&bytes)
            .filter(|s| s.tick == self.tick)
            .ok_or_else(|| invalid(format!("invalid client state at frame {frame}")))
    }

    fn read(&self, dir: &Path, frame: u64) -> io::Result<Vec<u8>> {
        let bytes = read_file(dir, &filename(frame), Some(WIDTH * HEIGHT * 3))?;
        Rgb24::new(WIDTH, HEIGHT, &bytes)
            .and_then(|rgb| self.image.verify(frame, rgb))
            .map_err(|_| invalid(format!("client receipt mismatch at frame {frame}")))?;
        Ok(bytes)
    }
}

impl Manifest {
    fn check(&self, schedule: &Schedule<'_>, dir: &Path) -> io::Result<()> {
        let plan = schedule.plan;
        if self.version != 1
            || self.clock != schedule.clock
            || self.format != "RGB24"
            || self.tape_sha256 != plan.digest
            || self.reference_seed != plan.seed()
            || self.samples.len() != plan.checkpoints().len()
        {
            return Err(invalid(
                "expected a complete v1 client capture for this tape",
            ));
        }
        self.producer.validate()?;
        let mut previous = None;
        for (index, sample) in self.samples.iter().enumerate() {
            schedule.check_step(index, previous, sample)?;
            let frame = sample.image.frame();
            sample.read(dir, frame)?;
            sample.state(dir, frame)?;
            previous = Some(sample);
        }
        Ok(())
    }
}

fn verified(schedule: &Schedule<'_>, dir: &Path) -> io::Result<Manifest> {
    let bytes = read_file(dir, MANIFEST, None)?;
    if read_file(dir, SEAL, Some(65))? != format!("{}\n", digest(&bytes)).as_bytes() {
        return Err(invalid("client manifest SHA-256 mismatch"));
    }
    let data: Manifest =
        serde_json::from_slice(&bytes).map_err(|_| invalid("malformed client manifest"))?;
    data.check(schedule, dir)?;
    Ok(data)
}

/// Validate the complete recording before using any of its states. A
/// mount with matching IDs but changed files can project different stats.
pub(super) fn states(
    plan: &Plan,
    dir: &Path,
    packs: &[PathBuf],
    route: Option<&Path>,
) -> io::Result<Vec<SaveData>> {
    let capture = verified(&Schedule::new(plan, route)?, dir)?;
    if capture.producer.pack_sha256 != pack_hashes(packs)? {
        return Err(invalid("client capture belongs to different pack contents"));
    }
    capture
        .samples
        .iter()
        .map(|s| s.state(dir, s.image.frame()))
        .collect()
}

/// Validate both recordings in full before reporting the earliest differing
/// image. A match on this input clock alone cannot prove event alignment.
pub fn compare(
    tape: &Path,
    dir: &Path,
    client: &Path,
    route: Option<&Path>,
) -> io::Result<Comparison> {
    let plan = Plan::read(tape)?;
    if dir.canonicalize()? == client.canonicalize()? {
        return Err(invalid(
            "expected distinct reference and client directories",
        ));
    }
    let (reference, _) = verified_manifest(&plan, dir)?;
    let native = verified(&Schedule::new(&plan, route)?, client)?;
    for (sample, second) in reference.checkpoints.iter().zip(&native.samples) {
        let frame = sample.frame;
        if (sample.width, sample.height) != second.image.dimensions() {
            return Ok(Comparison::Dimensions { frame });
        }
        if sample.files[2].sha256 != second.image.sha256() {
            return super::frames::pixel_difference(
                sample,
                &sample.files[2].checked_bytes(dir)?,
                &second.read(client, frame)?,
            );
        }
    }
    Ok(Comparison::Matched {
        count: native.samples.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kit_pack::MemorySource;
    #[test]
    fn a_capture_depends_on_both_pack_paths_and_contents() {
        let pack = |label, path, byte| {
            let mut s = MemorySource::new(label);
            s.insert(path, vec![byte]);
            pack_hash(&s).unwrap()
        };
        let original = pack("one", "a", 9);
        assert_eq!(pack("two", "a", 9), original);
        assert_ne!(pack("one", "b", 9), original);
        assert_ne!(pack("one", "a", 8), original);
    }
}
