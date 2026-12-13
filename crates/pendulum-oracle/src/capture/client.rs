//! Native display captures on the explicit first-checkpoint input clock.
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
const CLOCK: &str = "entry at tick zero, one fixed update per subsequent pad";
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
    #[schemars(extend("const" = CLOCK))]
    clock: String,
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

fn check_tick(previous: Option<&Sample>, frame: u64, tick: u64) -> io::Result<()> {
    // Menus can pause the world. The capture host never enables turbo.
    let valid = match previous {
        None => tick == 0,
        Some(p) => tick.checked_sub(p.tick).is_some_and(|dt| {
            frame
                .checked_sub(p.image.frame())
                .is_some_and(|df| dt <= df)
        }),
    };
    if !valid {
        return Err(invalid(format!("invalid client tick at frame {frame}")));
    }
    Ok(())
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
    plan: &'a Plan,
    dir: &'a Path,
    samples: Vec<Sample>,
}

impl<'a> Writer<'a> {
    pub fn create(plan: &'a Plan, dir: &'a Path) -> io::Result<Self> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
        Ok(Self {
            dir,
            plan,
            samples: Vec::new(),
        })
    }

    /// Bind the visible frame to the complete live state at this input
    /// boundary. A portable slot can omit unrecruited characters.
    pub fn sample(&mut self, frame: u64, state: &SaveData, rgb: &[u8]) -> io::Result<()> {
        let tick = state.tick;
        let point = self.plan.tape.checkpoints.get(self.samples.len());
        if point.map(|p| p.frame) != Some(frame) {
            return Err(invalid("unexpected client sample"));
        }
        check_tick(self.samples.last(), frame, tick)?;
        let image = Rgb24::new(WIDTH, HEIGHT, rgb)
            .and_then(|image| FrameReceipt::capture(frame, image))
            .map_err(|e| invalid(e.to_string()))?;
        write_new(&self.dir.join(filename(frame)), rgb)?;
        let bytes = serde_json::to_vec(state)?;
        write_new(&self.dir.join(state_name(frame)), &bytes)?;
        self.samples.push(Sample {
            tick,
            image,
            state_sha256: digest(&bytes),
        });
        Ok(())
    }

    pub fn finish(self, producer: Producer) -> io::Result<()> {
        producer.validate()?;
        let data = Manifest {
            version: 1,
            clock: CLOCK.into(),
            format: "RGB24".into(),
            tape_sha256: self.plan.digest.clone(),
            reference_seed: self.plan.seed(),
            producer,
            samples: self.samples,
        };
        data.check(self.plan, self.dir)?;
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
    fn check(&self, plan: &Plan, dir: &Path) -> io::Result<()> {
        if self.version != 1
            || self.clock != CLOCK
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
        for (frame, sample) in plan.checkpoints().zip(&self.samples) {
            check_tick(previous, frame, sample.tick)?;
            sample.read(dir, frame)?;
            sample.state(dir, frame)?;
            previous = Some(sample);
        }
        Ok(())
    }
}

fn verified(plan: &Plan, dir: &Path) -> io::Result<Manifest> {
    let bytes = read_file(dir, MANIFEST, None)?;
    if read_file(dir, SEAL, Some(65))? != format!("{}\n", digest(&bytes)).as_bytes() {
        return Err(invalid("client manifest SHA-256 mismatch"));
    }
    let data: Manifest =
        serde_json::from_slice(&bytes).map_err(|_| invalid("malformed client manifest"))?;
    data.check(plan, dir)?;
    Ok(data)
}

/// Validate the complete recording before using any of its states. A
/// mount with matching IDs but changed files can project different stats.
pub(super) fn states(plan: &Plan, dir: &Path, packs: &[PathBuf]) -> io::Result<Vec<SaveData>> {
    let capture = verified(plan, dir)?;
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
pub fn compare(tape: &Path, dir: &Path, client: &Path) -> io::Result<Comparison> {
    let plan = Plan::read(tape)?;
    if dir.canonicalize()? == client.canonicalize()? {
        return Err(invalid(
            "expected distinct reference and client directories",
        ));
    }
    let (reference, _) = verified_manifest(&plan, dir)?;
    let native = verified(&plan, client)?;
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
