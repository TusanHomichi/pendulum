//! `kit-oracle` lockstep backends and runners for Pendulum (`WorldSim` + `SnesOracle`).

use std::fmt;
use std::num::NonZeroU32;

use kit_oracle::backend::{EmulatorBackend, Identity, Video, WorkRam};
use kit_oracle::lockstep::{self, Position, RunError, by_boundary};
use kit_oracle::{Rgb24, sha256};
use pendulum_core::{
    FRAME_HEIGHT, FRAME_RGB24_LEN, FRAME_WIDTH, InputFrame, SoftwareFrameCompositor, WorldSim,
};

use crate::cpu::CpuError;
use crate::memory_map::{OracleMemoryMap, input_frame_to_snes_joypad};
use crate::model_check::{
    DEFAULT_FRAME_MAX_STEPS, ModelCheckMismatch, ModelCheckTolerance, SnesOracle,
};

/// Backend error surfaced by [`WorldSimBackend`] or [`SnesOracleBackend`].
#[derive(Debug)]
pub enum LockstepBackendError {
    Cpu(CpuError),
    Video(kit_oracle::Error),
}

impl fmt::Display for LockstepBackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cpu(err) => write!(f, "65C816 cpu error: {err}"),
            Self::Video(err) => write!(f, "video frame error: {err}"),
        }
    }
}

impl std::error::Error for LockstepBackendError {}

impl From<CpuError> for LockstepBackendError {
    fn from(err: CpuError) -> Self {
        Self::Cpu(err)
    }
}

impl From<kit_oracle::Error> for LockstepBackendError {
    fn from(err: kit_oracle::Error) -> Self {
        Self::Video(err)
    }
}

/// [`EmulatorBackend`] + [`Video`] adapter driving [`WorldSim`] and [`SoftwareFrameCompositor`].
pub struct WorldSimBackend {
    sim: WorldSim,
    compositor: SoftwareFrameCompositor,
    host_frame: u64,
    frame_rgb24: Vec<u8>,
    producer: String,
    boundary: String,
}

impl WorldSimBackend {
    /// Wraps `sim` and `compositor`, rendering the anchor RGB24 frame at `host_frame = 0`.
    #[must_use]
    pub fn new(sim: WorldSim, mut compositor: SoftwareFrameCompositor) -> Self {
        let mut frame_rgb24 = Vec::with_capacity(FRAME_RGB24_LEN);
        compositor.render_rgb24_into(&sim, &mut frame_rgb24);
        Self {
            sim,
            compositor,
            host_frame: 0,
            frame_rgb24,
            producer: format!("pendulum-core/{}", env!("CARGO_PKG_VERSION")),
            boundary: "post-worldsim-tick-60hz".to_string(),
        }
    }

    pub fn sim(&self) -> &WorldSim {
        &self.sim
    }

    pub fn sim_mut(&mut self) -> &mut WorldSim {
        &mut self.sim
    }

    pub fn compositor(&self) -> &SoftwareFrameCompositor {
        &self.compositor
    }

    pub fn compositor_mut(&mut self) -> &mut SoftwareFrameCompositor {
        &mut self.compositor
    }

    /// Re-renders the current frame buffer (for example after restoring a `SaveData` snapshot).
    pub fn refresh_video(&mut self) {
        self.compositor
            .render_rgb24_into(&self.sim, &mut self.frame_rgb24);
    }

    /// Returns the raw 256×224 RGB24 bytes of the most recently rendered frame.
    pub fn frame_bytes(&self) -> &[u8] {
        &self.frame_rgb24
    }

    /// Returns the lowercase SHA-256 hex digest of the most recently rendered RGB24 frame.
    #[must_use]
    pub fn frame_sha256(&self) -> String {
        sha256(&self.frame_rgb24)
    }
}

impl EmulatorBackend for WorldSimBackend {
    type Input = InputFrame;
    type Error = LockstepBackendError;

    fn identity(&self) -> Identity<'_> {
        Identity {
            producer: &self.producer,
            boundary: &self.boundary,
        }
    }

    fn host_frame(&self) -> u64 {
        self.host_frame
    }

    fn advance(&mut self, input: &Self::Input) -> Result<(), Self::Error> {
        self.sim.tick(*input);
        self.host_frame = self.host_frame.saturating_add(1);
        self.compositor
            .render_rgb24_into(&self.sim, &mut self.frame_rgb24);
        Ok(())
    }
}

impl Video for WorldSimBackend {
    fn video(&self) -> Result<Rgb24<'_>, Self::Error> {
        Rgb24::new(FRAME_WIDTH, FRAME_HEIGHT, &self.frame_rgb24)
            .map_err(LockstepBackendError::Video)
    }
}

/// [`EmulatorBackend`] + [`WorkRam`] adapter driving headless [`SnesOracle`] NMI frames.
pub struct SnesOracleBackend {
    oracle: SnesOracle,
    host_frame: u64,
    max_instructions_per_frame: usize,
    producer: String,
    boundary: String,
}

impl SnesOracleBackend {
    #[must_use]
    pub fn new(oracle: SnesOracle) -> Self {
        Self::with_step_limit(oracle, DEFAULT_FRAME_MAX_STEPS)
    }

    #[must_use]
    pub fn with_step_limit(oracle: SnesOracle, max_instructions_per_frame: usize) -> Self {
        Self {
            oracle,
            host_frame: 0,
            max_instructions_per_frame,
            producer: format!("pendulum-oracle-65c816/{}", env!("CARGO_PKG_VERSION")),
            boundary: "post-nmi-vblank-60hz".to_string(),
        }
    }

    pub fn oracle(&self) -> &SnesOracle {
        &self.oracle
    }

    pub fn oracle_mut(&mut self) -> &mut SnesOracle {
        &mut self.oracle
    }
}

impl EmulatorBackend for SnesOracleBackend {
    type Input = InputFrame;
    type Error = LockstepBackendError;

    fn identity(&self) -> Identity<'_> {
        Identity {
            producer: &self.producer,
            boundary: &self.boundary,
        }
    }

    fn host_frame(&self) -> u64 {
        self.host_frame
    }

    fn advance(&mut self, input: &Self::Input) -> Result<(), Self::Error> {
        let joy = input_frame_to_snes_joypad(*input);
        self.oracle
            .step_frame(joy, self.max_instructions_per_frame)?;
        self.host_frame = self.host_frame.saturating_add(1);
        Ok(())
    }
}

impl WorkRam for SnesOracleBackend {
    fn work_ram(&self, out: &mut Vec<u8>) -> Result<(), Self::Error> {
        out.clear();
        out.extend_from_slice(self.oracle.bus().wram());
        Ok(())
    }
}

/// Observation mismatch returned from [`run_world_lockstep`] or [`run_self_determinism_lockstep`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockstepObservationError {
    ModelMismatch(ModelCheckMismatch),
    Video(String),
    WorkRamRead(String),
}

impl fmt::Display for LockstepObservationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModelMismatch(m) => write!(f, "{m:?}"),
            Self::Video(msg) => f.write_str(msg),
            Self::WorkRamRead(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for LockstepObservationError {}

/// Summary of a [`kit_oracle::lockstep::run`] synthetic model check between [`SnesOracleBackend`] and [`WorldSimBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockstepModelReport {
    pub last_position: Position,
    pub checks_passed: usize,
    pub final_frame_sha256: String,
}

/// Summary of a [`kit_oracle::lockstep::run`] zero-tolerance RGB24 determinism check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeterminismLockstepReport {
    pub last_position: Position,
    pub frames_compared: usize,
    pub final_frame_sha256: String,
}

fn wram_offset(addr24: u32) -> Option<usize> {
    if (0x7E_0000..=0x7F_FFFF).contains(&addr24) {
        Some((addr24 - 0x7E_0000) as usize)
    } else {
        None
    }
}

fn read_wram_u16(wram: &[u8], addr24: u32) -> Option<u16> {
    let off = wram_offset(addr24)?;
    let lo = *wram.get(off)?;
    let hi = *wram.get(off + 1)?;
    Some(u16::from_le_bytes([lo, hi]))
}

fn read_wram_flag(wram: &[u8], addr24: u32, bit: u8) -> Option<bool> {
    let off = wram_offset(addr24)?;
    let byte = *wram.get(off)?;
    Some(((byte >> (bit & 7)) & 1) != 0)
}

/// Runs the synthetic 65C816 [`SnesOracleBackend`] and [`WorldSimBackend`] in lockstep via [`kit_oracle::lockstep::run`],
/// verifying WRAM coordinates/flags and valid 256×224 RGB24 software rendering on every frame.
pub fn run_world_lockstep(
    oracle: &mut SnesOracleBackend,
    sim: &mut WorldSimBackend,
    mem_map: &OracleMemoryMap,
    inputs: &[InputFrame],
    tolerance: ModelCheckTolerance,
) -> Result<
    LockstepModelReport,
    RunError<LockstepBackendError, LockstepBackendError, LockstepObservationError>,
> {
    let scale = mem_map.coord_subpx_scale.max(1) as f32;
    let mut wram = Vec::new();
    let mut checks_passed = 0usize;
    let mut final_frame_sha256 = String::new();
    let limit = NonZeroU32::new(1).expect("non-zero");

    let last_position = lockstep::run(
        by_boundary(oracle),
        by_boundary(sim),
        inputs.iter().copied(),
        limit,
        |pos, ref_host, cand_host| {
            ref_host
                .work_ram(&mut wram)
                .map_err(|e| LockstepObservationError::WorkRamRead(e.to_string()))?;

            let ox_raw = read_wram_u16(&wram, mem_map.player_x_addr).ok_or_else(|| {
                LockstepObservationError::WorkRamRead(format!(
                    "player_x address ${:06X} outside WRAM",
                    mem_map.player_x_addr
                ))
            })?;
            let oy_raw = read_wram_u16(&wram, mem_map.player_y_addr).ok_or_else(|| {
                LockstepObservationError::WorkRamRead(format!(
                    "player_y address ${:06X} outside WRAM",
                    mem_map.player_y_addr
                ))
            })?;

            let oracle_px = (
                (f32::from(ox_raw) / scale).round() as i32,
                (f32::from(oy_raw) / scale).round() as i32,
            );
            let (cx, cy) = cand_host.sim().player_pos_px();
            let core_px = (cx.round() as i32, cy.round() as i32);

            if (oracle_px.0 - core_px.0).abs() > tolerance.position_px
                || (oracle_px.1 - core_px.1).abs() > tolerance.position_px
            {
                return Err(LockstepObservationError::ModelMismatch(
                    ModelCheckMismatch::PlayerPosition {
                        frame: (pos.input - 1) as usize,
                        oracle_px,
                        core_px,
                    },
                ));
            }
            checks_passed += 1;

            for binding in &mem_map.flags {
                let oracle_flag = read_wram_flag(&wram, binding.snes_addr, binding.bit)
                    .ok_or_else(|| {
                        LockstepObservationError::WorkRamRead(format!(
                            "flag address ${:06X} outside WRAM",
                            binding.snes_addr
                        ))
                    })?;
                let core_flag = cand_host.sim().flag(&binding.core_flag);
                if oracle_flag != core_flag {
                    return Err(LockstepObservationError::ModelMismatch(
                        ModelCheckMismatch::StoryFlag {
                            frame: (pos.input - 1) as usize,
                            core_flag: binding.core_flag.clone(),
                            snes_addr: binding.snes_addr,
                            bit: binding.bit,
                            oracle: oracle_flag,
                            core: core_flag,
                        },
                    ));
                }
                checks_passed += 1;
            }

            // Ensure the software frame compositor produces a valid 256x224 RGB24 frame.
            let _ = cand_host
                .video()
                .map_err(|e| LockstepObservationError::Video(e.to_string()))?;
            final_frame_sha256 = cand_host.frame_sha256();
            Ok(())
        },
    )?;

    Ok(LockstepModelReport {
        last_position,
        checks_passed,
        final_frame_sha256,
    })
}

/// Runs two independent [`WorldSimBackend`] instances in lockstep via [`kit_oracle::lockstep::run`],
/// asserting zero-tolerance 256×224 RGB24 pixel equality on every consumed input.
pub fn run_self_determinism_lockstep(
    left: &mut WorldSimBackend,
    right: &mut WorldSimBackend,
    inputs: &[InputFrame],
) -> Result<
    DeterminismLockstepReport,
    RunError<LockstepBackendError, LockstepBackendError, LockstepObservationError>,
> {
    let mut frames_compared = 0usize;
    let mut final_frame_sha256 = String::new();
    let limit = NonZeroU32::new(1).expect("non-zero");

    let last_position = lockstep::run(
        by_boundary(left),
        by_boundary(right),
        inputs.iter().copied(),
        limit,
        |_pos, l, r| {
            let lv = l
                .video()
                .map_err(|e| LockstepObservationError::Video(e.to_string()))?;
            let rv = r
                .video()
                .map_err(|e| LockstepObservationError::Video(e.to_string()))?;
            let mismatch = lv
                .first_mismatch(rv, lv.bounds())
                .map_err(|e| LockstepObservationError::Video(e.to_string()))?;
            if let Some(m) = mismatch {
                return Err(LockstepObservationError::Video(format!(
                    "RGB24 determinism mismatch: {m}"
                )));
            }
            frames_compared += 1;
            final_frame_sha256 = l.frame_sha256();
            Ok(())
        },
    )?;

    Ok(DeterminismLockstepReport {
        last_position,
        frames_compared,
        final_frame_sha256,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use pendulum_core::ContentStack;

    use crate::model_check::DEFAULT_BOOT_MAX_STEPS;
    use crate::synth::{
        build_synthetic_world_sim, build_world_model_test_rom, default_world_model_inputs,
    };

    use super::*;

    #[test]
    fn kit_oracle_lockstep_verifies_synthetic_world_and_renders_rgb24() {
        let mut raw_oracle = SnesOracle::from_hirom_bytes(build_world_model_test_rom());
        raw_oracle.boot(DEFAULT_BOOT_MAX_STEPS).expect("boot");
        let mut oracle = SnesOracleBackend::new(raw_oracle);

        let (raw_sim, mem_map) = build_synthetic_world_sim();
        let mut sim = WorldSimBackend::new(
            raw_sim,
            SoftwareFrameCompositor::from_tilesets(BTreeMap::new()),
        );

        let inputs = default_world_model_inputs();
        let report = run_world_lockstep(
            &mut oracle,
            &mut sim,
            &mem_map,
            &inputs,
            ModelCheckTolerance::default(),
        )
        .expect("lockstep passes");

        assert_eq!(report.last_position.input, inputs.len() as u64);
        assert_eq!(report.checks_passed, inputs.len() * 2);
        assert_eq!(report.final_frame_sha256.len(), 64);
    }

    #[test]
    fn kit_oracle_lockstep_detects_forced_wram_divergence() {
        let mut raw_oracle = SnesOracle::from_hirom_bytes(build_world_model_test_rom());
        raw_oracle.boot(DEFAULT_BOOT_MAX_STEPS).expect("boot");
        raw_oracle.bus_mut().write_u16(0x7E_0200, 999);
        let mut oracle = SnesOracleBackend::new(raw_oracle);

        let (raw_sim, mem_map) = build_synthetic_world_sim();
        let mut sim = WorldSimBackend::new(
            raw_sim,
            SoftwareFrameCompositor::from_tilesets(BTreeMap::new()),
        );

        let err = run_world_lockstep(
            &mut oracle,
            &mut sim,
            &mem_map,
            &[InputFrame::default()],
            ModelCheckTolerance::default(),
        )
        .expect_err("corrupted WRAM must fail lockstep");
        assert!(matches!(
            err,
            RunError::Observation(
                _,
                LockstepObservationError::ModelMismatch(ModelCheckMismatch::PlayerPosition { .. })
            )
        ));
    }

    #[test]
    fn kit_oracle_self_determinism_lockstep_matches_sandbox_rgb24_zero_tolerance() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack_l = ContentStack::mount([&pack]).expect("mount left");
        let stack_r = ContentStack::mount([&pack]).expect("mount right");
        let sim_l = WorldSim::new(stack_l.load_database().expect("db l")).expect("sim l");
        let sim_r = WorldSim::new(stack_r.load_database().expect("db r")).expect("sim r");
        let mut left = WorldSimBackend::new(sim_l, SoftwareFrameCompositor::new(stack_l));
        let mut right = WorldSimBackend::new(sim_r, SoftwareFrameCompositor::new(stack_r));

        let inputs: Vec<InputFrame> = (0..30)
            .map(|i| match i % 5 {
                0..=2 => InputFrame {
                    move_y: -1,
                    ..InputFrame::default()
                },
                3 => InputFrame {
                    confirm_pressed: true,
                    ..InputFrame::default()
                },
                _ => InputFrame::default(),
            })
            .collect();

        let report = run_self_determinism_lockstep(&mut left, &mut right, &inputs)
            .expect("self-determinism lockstep passes");
        assert_eq!(report.frames_compared, inputs.len());
        assert_eq!(report.final_frame_sha256.len(), 64);
    }
}
