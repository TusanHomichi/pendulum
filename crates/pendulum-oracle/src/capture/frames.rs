//! Private receipts for the full, unscaled RGB24 images in a sealed recording.
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

use kit_oracle::{FrameReceipt, Rgb24};
use schemars::JsonSchema;
use serde::Serialize;

use super::{CLOCK, Plan, invalid, verified_manifest};

/// The recording hash pins the capture settings, producer and source artifacts.
/// Frame numbers use the recording clock, independent of the client's tick counter.
#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct FrameReceipts {
    #[schemars(range(min = 1, max = 1))]
    version: u32,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    recording_sha256: String,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    tape_sha256: String,
    seed: u64,
    #[schemars(extend("const" = CLOCK))]
    clock: String,
    #[schemars(extend("const" = "RGB24"))]
    format: String,
    #[schemars(length(min = 1))]
    // The receipt format is shared. Only this producer restricts video modes.
    #[schemars(extend("allOf" = [{"items": {"properties": {
        "width": {"enum": [256, 512]},
        "height": {"enum": [224, 239, 448, 478]}
    }}}]))]
    frames: Vec<FrameReceipt>,
}

/// Export in tape order. Never create an output for an incomplete recording
/// or overwrite an earlier receipt, including through a symlink.
pub fn export(tape: &Path, dir: &Path, out: &Path) -> io::Result<usize> {
    let (manifest, recording_sha256) = verified_manifest(&Plan::read(tape)?, dir)?;
    let receipts = FrameReceipts {
        version: 1,
        recording_sha256,
        tape_sha256: manifest.tape_sha256,
        seed: manifest.seed,
        clock: manifest.clock,
        format: manifest.format,
        frames: manifest
            .checkpoints
            .into_iter()
            .map(|sample| {
                let [_, _, image] = sample.files;
                FrameReceipt::from_digest(sample.frame, sample.width, sample.height, image.sha256)
                    .map_err(|error| invalid(error.to_string()))
            })
            .collect::<io::Result<_>>()?,
    };
    let mut output = OpenOptions::new();
    output.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        output.mode(0o600);
    }
    let mut bytes = serde_json::to_vec_pretty(&receipts)?;
    bytes.push(b'\n');
    output.open(out)?.write_all(&bytes)?;
    Ok(receipts.frames.len())
}

/// Result for two valid recordings in tape order. Coordinates start at
/// the top left of the unscaled RGB image.
#[derive(Debug, PartialEq, Eq)]
pub enum Comparison {
    Matched { count: usize },
    Dimensions { frame: u64 },
    Pixel { frame: u64, x: usize, y: usize },
}

/// Compare the full frames of two sealed recordings against a single tape.
/// Matching pixels do not establish that the recordings used the same build.
pub fn compare(tape: &Path, dir: &Path, other: &Path) -> io::Result<Comparison> {
    let plan = Plan::read(tape)?;
    if dir.canonicalize()? == other.canonicalize()? {
        return Err(invalid("expected two distinct recording directories"));
    }
    let (manifest, _) = verified_manifest(&plan, dir)?;
    let (repeat, _) = verified_manifest(&plan, other)?;
    for (sample, second) in manifest.checkpoints.iter().zip(&repeat.checkpoints) {
        let frame = sample.frame;
        if (sample.width, sample.height) != (second.width, second.height) {
            return Ok(Comparison::Dimensions { frame });
        }
        // Both seals and all file digests have been checked. Read again only
        // to locate a difference, guarding against changes since verification.
        if sample.files[2].sha256 == second.files[2].sha256 {
            continue;
        }
        let reference = sample.files[2].checked_bytes(dir)?;
        let candidate = second.files[2].checked_bytes(other)?;
        return pixel_difference(sample, &reference, &candidate);
    }
    Ok(Comparison::Matched {
        count: manifest.checkpoints.len(),
    })
}

pub(super) fn pixel_difference(
    sample: &super::Sample,
    reference: &[u8],
    candidate: &[u8],
) -> io::Result<Comparison> {
    let left =
        Rgb24::new(sample.width, sample.height, reference).map_err(|e| invalid(e.to_string()))?;
    let right =
        Rgb24::new(sample.width, sample.height, candidate).map_err(|e| invalid(e.to_string()))?;
    let pixel = left
        .first_mismatch(right, left.bounds())
        .map_err(|e| invalid(e.to_string()))?
        .ok_or_else(|| invalid("different frame hashes for identical pixels"))?;
    Ok(Comparison::Pixel {
        frame: sample.frame,
        x: pixel.x,
        y: pixel.y,
    })
}
