//! Persistent single-APU N-SPC audio session sharing ARAM and all 8 hardware
//! S-DSP voices between live music playback and CPUIO `$18` sound effects.

use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kit_audio::{
    LiveAudioEngine, LiveSendError, LiveStreamConfig, LiveStreamHandle, LiveStreamStats,
    StereoStream, live_stereo_stream,
};
use s_apu::{
    DSP_SAMPLE_RATE, SPC_FILE_SIZE, SPC_HEADER_MAGIC, SnesApu, SpcError, VOICE_COUNT, VoiceState,
};

const DRIVER_SIGNATURE_START: usize = 0x0200;
const DRIVER_SIGNATURE_LEN: usize = 0x0099;
const DEFAULT_SFX_BANK_ARAM: u16 = 0x2F00;
const DEFAULT_SFX_BANK_MAX_LEN: usize = 0x1800;
const DRIVER_BOOT_FRAMES: usize = 1_200;
const ACK_WAIT_FRAMES: usize = 1_024;
const COOLDOWN_FRAMES: usize = 64;
const SFX_CMD_PLAY: u8 = 0x18;
const MAX_PENDING_SFX: usize = 16;

/// Checks whether `song_spc` runs the same N-SPC driver as `driver_spc` and leaves
/// `[bank_aram_addr .. bank_aram_addr + bank_len]` untouched so live SFX banks can
/// be mounted into ARAM without clobbering song sequence data.
pub fn supports_shared_nspc_sfx(
    song_spc: &[u8],
    driver_spc: &[u8],
    bank_aram_addr: u16,
    bank_len: usize,
) -> bool {
    if song_spc.len() < SPC_FILE_SIZE || driver_spc.len() < SPC_FILE_SIZE {
        return false;
    }
    if &song_spc[..SPC_HEADER_MAGIC.len()] != SPC_HEADER_MAGIC
        || &driver_spc[..SPC_HEADER_MAGIC.len()] != SPC_HEADER_MAGIC
    {
        return false;
    }

    let song_aram = &song_spc[0x0100..0x1_0100];
    let driver_aram = &driver_spc[0x0100..0x1_0100];

    let sig_end = DRIVER_SIGNATURE_START + DRIVER_SIGNATURE_LEN;
    if song_aram[DRIVER_SIGNATURE_START..sig_end] != driver_aram[DRIVER_SIGNATURE_START..sig_end] {
        return false;
    }

    let start = usize::from(bank_aram_addr);
    let Some(end) = start
        .checked_add(bank_len)
        .filter(|&e| e <= song_aram.len())
    else {
        return false;
    };
    song_aram[start..end] == driver_aram[start..end]
}

/// Commands accepted by a running [`LiveNspcSession`].
#[derive(Debug, Clone)]
pub enum LiveNspcCommand {
    /// Load a music `.spc` snapshot into the persistent APU.
    LoadMusic {
        spc_bytes: Arc<[u8]>,
        driver_spc: Option<Arc<[u8]>>,
    },
    /// Stop music playback and silence the APU (a later `PlayBankSfx` can boot the SFX driver).
    StopMusic,
    /// Trigger an N-SPC SFX bank entry via CPUIO command `$18` on the live APU.
    PlayBankSfx {
        driver_spc: Arc<[u8]>,
        bank_bytes: Arc<[u8]>,
        bank_aram_addr: u16,
        sfx_id: u8,
        pan: u8,
        volume: u8,
    },
    /// Reset the persistent APU and clear queued commands (used on pack switch / hot reload).
    Reset,
}

/// Runtime counters for verifying live N-SPC voice sharing and CPUIO handshakes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiveNspcStats {
    pub music_loads: u64,
    pub driver_boots: u64,
    pub bank_mounts: u64,
    pub sfx_queued: u64,
    pub sfx_sent: u64,
    pub sfx_acked: u64,
    pub sfx_timed_out: u64,
    pub sfx_rejected: u64,
    pub shared_voice_sfx: u64,
    pub active_voice_mask: u8,
}

#[derive(Debug, Clone)]
struct PendingBankSfx {
    driver_spc: Arc<[u8]>,
    bank_bytes: Arc<[u8]>,
    bank_aram_addr: u16,
    sfx_id: u8,
    pan: u8,
    volume: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionMode {
    Idle,
    /// Playing an `.spc` that cannot share `$2F00` with retail SFX banks.
    MusicOnly,
    /// Running a compatible N-SPC driver (with or without active music) that accepts CPUIO `$18`.
    SharedNspc {
        playing_music: bool,
        mounted_bank_addr: u16,
        mounted_bank_hash: u64,
        boot_frames_left: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CpuIoState {
    Idle,
    WaitingAck { cmd: u8, remaining_frames: usize },
    Cooldown { remaining_frames: usize },
}

/// Persistent single-APU N-SPC synthesizer sharing ARAM and all 8 S-DSP voices
/// between music and CPUIO `$18` sound effects.
#[derive(Debug, Clone)]
pub struct LiveNspcSession {
    apu: SnesApu,
    mode: SessionMode,
    cpuio: CpuIoState,
    pending_sfx: VecDeque<PendingBankSfx>,
    active_music_spc: Option<Vec<u8>>,
    active_driver_hash: Option<u64>,
    stats: LiveNspcStats,
    shared_sfx_flag: Arc<AtomicBool>,
}

impl Default for LiveNspcSession {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveNspcSession {
    /// Creates an idle live N-SPC session backed by one [`SnesApu`].
    pub fn new() -> Self {
        Self::with_shared_flag(Arc::new(AtomicBool::new(true)))
    }

    fn with_shared_flag(shared_sfx_flag: Arc<AtomicBool>) -> Self {
        Self {
            apu: SnesApu::new(),
            mode: SessionMode::Idle,
            cpuio: CpuIoState::Idle,
            pending_sfx: VecDeque::new(),
            active_music_spc: None,
            active_driver_hash: None,
            stats: LiveNspcStats::default(),
            shared_sfx_flag,
        }
    }

    /// Whether the session can currently accept [`LiveNspcCommand::PlayBankSfx`] without
    /// clobbering active music sequence memory.
    pub fn accepts_shared_bank_sfx(&self) -> bool {
        !matches!(self.mode, SessionMode::MusicOnly)
    }

    /// Snapshot of runtime counters and active hardware voice mask.
    pub fn stats(&self) -> LiveNspcStats {
        self.stats
    }

    /// Read-only snapshot of all 8 hardware S-DSP voices on the persistent APU.
    pub fn voice_states(&self) -> [VoiceState; VOICE_COUNT] {
        core::array::from_fn(|i| self.apu.voice_state(i))
    }

    /// Read-only access to the underlying [`SnesApu`].
    pub fn apu(&self) -> &SnesApu {
        &self.apu
    }

    /// Applies one [`LiveNspcCommand`] synchronously.
    pub fn apply(&mut self, command: LiveNspcCommand) -> Result<(), SpcError> {
        match command {
            LiveNspcCommand::LoadMusic {
                spc_bytes,
                driver_spc,
            } => self.load_music(&spc_bytes, driver_spc.as_deref()),
            LiveNspcCommand::StopMusic => {
                self.stop_music();
                Ok(())
            }
            LiveNspcCommand::PlayBankSfx {
                driver_spc,
                bank_bytes,
                bank_aram_addr,
                sfx_id,
                pan,
                volume,
            } => self.play_bank_sfx(driver_spc, bank_bytes, bank_aram_addr, sfx_id, pan, volume),
            LiveNspcCommand::Reset => {
                self.reset();
                Ok(())
            }
        }
    }

    /// Loads a music `.spc` snapshot into the persistent APU.
    pub fn load_music(
        &mut self,
        spc_bytes: &[u8],
        driver_spc: Option<&[u8]>,
    ) -> Result<(), SpcError> {
        self.apu.load_spc(spc_bytes)?;
        self.cpuio = CpuIoState::Idle;
        self.pending_sfx.clear();
        self.active_music_spc = Some(spc_bytes.to_vec());
        self.active_driver_hash = driver_spc.map(fnv1a64);
        self.stats.music_loads += 1;

        let supports_shared = driver_spc.is_some_and(|drv| {
            supports_shared_nspc_sfx(
                spc_bytes,
                drv,
                DEFAULT_SFX_BANK_ARAM,
                DEFAULT_SFX_BANK_MAX_LEN,
            )
        });
        if supports_shared {
            self.mode = SessionMode::SharedNspc {
                playing_music: true,
                mounted_bank_addr: 0,
                mounted_bank_hash: 0,
                boot_frames_left: DRIVER_BOOT_FRAMES,
            };
            self.shared_sfx_flag.store(true, Ordering::Release);
        } else {
            self.mode = SessionMode::MusicOnly;
            self.shared_sfx_flag.store(false, Ordering::Release);
        }
        Ok(())
    }

    /// Silences music playback and returns the session to idle.
    pub fn stop_music(&mut self) {
        self.apu.reset();
        self.mode = SessionMode::Idle;
        self.cpuio = CpuIoState::Idle;
        self.pending_sfx.clear();
        self.active_music_spc = None;
        self.active_driver_hash = None;
        self.shared_sfx_flag.store(true, Ordering::Release);
        self.stats.active_voice_mask = 0;
    }

    /// Resets the session completely.
    pub fn reset(&mut self) {
        self.stop_music();
    }

    /// Queues an N-SPC bank sound effect on the persistent APU.
    ///
    /// When compatible music is already playing, the SFX bank is mounted into ARAM
    /// (`bank_aram_addr`) and triggered via CPUIO `$18` directly on the live music APU
    /// so music and SFX share all 8 S-DSP voices. When idle, `driver_spc` is booted once
    /// and reused for subsequent sound effects.
    pub fn play_bank_sfx(
        &mut self,
        driver_spc: Arc<[u8]>,
        bank_bytes: Arc<[u8]>,
        bank_aram_addr: u16,
        sfx_id: u8,
        pan: u8,
        volume: u8,
    ) -> Result<(), SpcError> {
        if matches!(self.mode, SessionMode::MusicOnly) {
            self.stats.sfx_rejected += 1;
            return Ok(());
        }

        // Reject banks whose actual destination + length exceed 64 KiB ARAM rather than
        // silently truncating or corrupting neighboring memory.
        if usize::from(bank_aram_addr)
            .checked_add(bank_bytes.len())
            .is_none_or(|end| end > 65_536)
        {
            self.stats.sfx_rejected += 1;
            return Ok(());
        }

        let driver_hash = fnv1a64(&driver_spc);
        match self.mode {
            SessionMode::Idle => {
                self.apu.load_spc(&driver_spc)?;
                self.cpuio = CpuIoState::Idle;
                self.active_driver_hash = Some(driver_hash);
                self.stats.driver_boots += 1;
                self.mode = SessionMode::SharedNspc {
                    playing_music: false,
                    mounted_bank_addr: 0,
                    mounted_bank_hash: 0,
                    boot_frames_left: DRIVER_BOOT_FRAMES,
                };
                self.shared_sfx_flag.store(true, Ordering::Release);
            }
            SessionMode::SharedNspc {
                playing_music: true,
                ..
            } => {
                // Validate the actual queued driver identity, destination address, and full
                // bank byte range against the currently playing music snapshot.
                let compatible = self.active_music_spc.as_deref().is_some_and(|song| {
                    supports_shared_nspc_sfx(song, &driver_spc, bank_aram_addr, bank_bytes.len())
                });
                if !compatible {
                    self.stats.sfx_rejected += 1;
                    return Ok(());
                }
            }
            SessionMode::SharedNspc {
                playing_music: false,
                ..
            } => {
                // Idle SFX driver switched to a different driver binary: reboot cleanly.
                if self.active_driver_hash != Some(driver_hash) {
                    self.apu.load_spc(&driver_spc)?;
                    self.cpuio = CpuIoState::Idle;
                    self.pending_sfx.clear();
                    self.active_driver_hash = Some(driver_hash);
                    self.stats.driver_boots += 1;
                    self.mode = SessionMode::SharedNspc {
                        playing_music: false,
                        mounted_bank_addr: 0,
                        mounted_bank_hash: 0,
                        boot_frames_left: DRIVER_BOOT_FRAMES,
                    };
                }
            }
            SessionMode::MusicOnly => unreachable!(),
        }

        if self.pending_sfx.len() >= MAX_PENDING_SFX {
            self.pending_sfx.pop_front();
        }
        self.pending_sfx.push_back(PendingBankSfx {
            driver_spc,
            bank_bytes,
            bank_aram_addr,
            sfx_id,
            pan,
            volume: volume.min(0x7F),
        });
        self.stats.sfx_queued += 1;
        Ok(())
    }

    /// Renders stereo interleaved `f32` samples at native 32 kHz (`DSP_SAMPLE_RATE`).
    pub fn render_stereo(&mut self, interleaved_out: &mut [f32]) {
        if matches!(self.mode, SessionMode::Idle) {
            interleaved_out.fill(0.0);
            self.stats.active_voice_mask = 0;
            return;
        }

        let frames = interleaved_out.len() / 2;
        const CHUNK_FRAMES: usize = 256;
        let mut chunk = [[0i16; 2]; CHUNK_FRAMES];
        let mut offset = 0usize;

        while offset < frames {
            let needs_step_loop = matches!(
                self.mode,
                SessionMode::SharedNspc {
                    boot_frames_left,
                    ..
                } if boot_frames_left > 0
            ) || !matches!(self.cpuio, CpuIoState::Idle)
                || !self.pending_sfx.is_empty();

            if !needs_step_loop {
                let take = (frames - offset).min(CHUNK_FRAMES);
                self.apu.clock_native_samples(&mut chunk[..take]);
                for (i, &[l, r]) in chunk[..take].iter().enumerate() {
                    let idx = (offset + i) * 2;
                    interleaved_out[idx] = f32::from(l) / 32_768.0;
                    interleaved_out[idx + 1] = f32::from(r) / 32_768.0;
                }
                offset += take;
            } else {
                let [l, r] = self.step_one_managed_frame();
                let idx = offset * 2;
                interleaved_out[idx] = f32::from(l) / 32_768.0;
                interleaved_out[idx + 1] = f32::from(r) / 32_768.0;
                offset += 1;
            }
        }

        if !interleaved_out.len().is_multiple_of(2)
            && let Some(last) = interleaved_out.last_mut()
        {
            *last = 0.0;
        }

        let mut mask = 0u8;
        for v in 0..VOICE_COUNT {
            if self.apu.dsp().voice_active(v) && self.apu.dsp().voice_env(v) > 0 {
                mask |= 1u8 << v;
            }
        }
        self.stats.active_voice_mask = mask;
    }

    fn step_one_managed_frame(&mut self) -> [i16; 2] {
        if let SessionMode::SharedNspc {
            boot_frames_left, ..
        } = &mut self.mode
            && *boot_frames_left > 0
        {
            *boot_frames_left -= 1;
            return self.apu.clock_native_sample();
        }

        match self.cpuio {
            CpuIoState::Idle => {
                if let Some(next) = self.pending_sfx.pop_front() {
                    self.dispatch_pending_sfx(next);
                }
            }
            CpuIoState::WaitingAck {
                cmd,
                remaining_frames,
            } => {
                if self.apu.read_cpu_port(0) == cmd {
                    self.apu.write_cpu_port(0, 0x00);
                    self.stats.sfx_acked += 1;
                    self.cpuio = CpuIoState::Cooldown {
                        remaining_frames: COOLDOWN_FRAMES,
                    };
                } else if remaining_frames <= 1 {
                    self.apu.write_cpu_port(0, 0x00);
                    self.stats.sfx_timed_out += 1;
                    self.cpuio = CpuIoState::Cooldown {
                        remaining_frames: COOLDOWN_FRAMES,
                    };
                } else {
                    self.cpuio = CpuIoState::WaitingAck {
                        cmd,
                        remaining_frames: remaining_frames - 1,
                    };
                }
            }
            CpuIoState::Cooldown { remaining_frames } => {
                if remaining_frames <= 1 {
                    self.cpuio = CpuIoState::Idle;
                } else {
                    self.cpuio = CpuIoState::Cooldown {
                        remaining_frames: remaining_frames - 1,
                    };
                }
            }
        }

        self.apu.clock_native_sample()
    }

    fn dispatch_pending_sfx(&mut self, sfx: PendingBankSfx) {
        let SessionMode::SharedNspc {
            playing_music,
            mounted_bank_addr,
            mounted_bank_hash,
            ..
        } = &mut self.mode
        else {
            return;
        };

        let dst = usize::from(sfx.bank_aram_addr);
        let Some(end) = dst
            .checked_add(sfx.bank_bytes.len())
            .filter(|&e| e <= 65_536)
        else {
            self.stats.sfx_rejected += 1;
            return;
        };
        let _ = &sfx.driver_spc;
        let bank_hash = fnv1a64(&sfx.bank_bytes);
        if *mounted_bank_addr != sfx.bank_aram_addr || *mounted_bank_hash != bank_hash {
            self.apu.cpu_mut().aram[dst..end].copy_from_slice(&sfx.bank_bytes);
            *mounted_bank_addr = sfx.bank_aram_addr;
            *mounted_bank_hash = bank_hash;
            self.stats.bank_mounts += 1;
        }

        self.apu.write_cpu_port(1, sfx.sfx_id);
        self.apu.write_cpu_port(2, sfx.pan);
        self.apu.write_cpu_port(3, sfx.volume);
        self.apu.write_cpu_port(0, SFX_CMD_PLAY);
        self.stats.sfx_sent += 1;
        if *playing_music {
            self.stats.shared_voice_sfx += 1;
        }
        self.cpuio = CpuIoState::WaitingAck {
            cmd: SFX_CMD_PLAY,
            remaining_frames: ACK_WAIT_FRAMES,
        };
    }
}

impl LiveAudioEngine for LiveNspcSession {
    type Command = LiveNspcCommand;

    fn apply(&mut self, cmd: Self::Command) {
        let _ = LiveNspcSession::apply(self, cmd);
    }

    fn render_stereo(&mut self, interleaved_out: &mut [f32]) {
        LiveNspcSession::render_stereo(self, interleaved_out);
    }
}

/// Thread-safe control handle for a streaming [`LiveNspcSession`] backed by
/// [`kit_audio::LiveStreamHandle`].
#[derive(Clone, Debug)]
pub struct LiveNspcHandle {
    inner: LiveStreamHandle<LiveNspcCommand>,
    shared_sfx_flag: Arc<AtomicBool>,
}

impl LiveNspcHandle {
    /// Attempts to enqueue a command without blocking the audio callback.
    ///
    /// Returns [`LiveSendError::Full`] if the bounded queue is saturated or
    /// [`LiveSendError::Disconnected`] if the stream was shut down or dropped.
    pub fn try_send(&self, command: LiveNspcCommand) -> Result<(), LiveSendError<LiveNspcCommand>> {
        self.inner.try_send(command)
    }

    /// Loads a music `.spc` snapshot into the live session.
    ///
    /// Shared-SFX eligibility (`accepts_shared_bank_sfx`) is owned exclusively
    /// by the callback session and updated in command order when applied.
    pub fn load_music(
        &self,
        spc_bytes: Arc<[u8]>,
        driver_spc: Option<Arc<[u8]>>,
    ) -> Result<(), LiveSendError<LiveNspcCommand>> {
        self.try_send(LiveNspcCommand::LoadMusic {
            spc_bytes,
            driver_spc,
        })
    }

    /// Stops music playback on the live session.
    pub fn stop_music(&self) -> Result<(), LiveSendError<LiveNspcCommand>> {
        self.try_send(LiveNspcCommand::StopMusic)
    }

    /// Triggers an N-SPC bank SFX on the live session via CPUIO `$18`.
    pub fn play_bank_sfx(
        &self,
        driver_spc: Arc<[u8]>,
        bank_bytes: Arc<[u8]>,
        bank_aram_addr: u16,
        sfx_id: u8,
        pan: u8,
        volume: u8,
    ) -> Result<(), LiveSendError<LiveNspcCommand>> {
        self.try_send(LiveNspcCommand::PlayBankSfx {
            driver_spc,
            bank_bytes,
            bank_aram_addr,
            sfx_id,
            pan,
            volume,
        })
    }

    /// Resets the live session (used on pack switch / hot reload).
    pub fn reset(&self) -> Result<(), LiveSendError<LiveNspcCommand>> {
        self.try_send(LiveNspcCommand::Reset)
    }

    /// Requests clean stream shutdown (silencing subsequent blocks immediately).
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }

    /// Returns live stream transport telemetry.
    #[must_use]
    pub fn stats(&self) -> LiveStreamStats {
        self.inner.stats()
    }

    /// Whether the currently loaded track allows live `$2F00` SFX bank sharing.
    pub fn accepts_shared_bank_sfx(&self) -> bool {
        self.shared_sfx_flag.load(Ordering::Acquire)
    }
}

/// Spawns one persistent [`StereoStream`] backed by a single [`LiveNspcSession`] and
/// returns its thread-safe [`LiveNspcHandle`].
pub fn live_nspc_stream() -> (LiveNspcHandle, StereoStream) {
    let rate = NonZeroU32::new(DSP_SAMPLE_RATE).expect("non-zero DSP sample rate");
    let shared_sfx_flag = Arc::new(AtomicBool::new(true));
    let session = LiveNspcSession::with_shared_flag(Arc::clone(&shared_sfx_flag));
    let (inner, stream) = live_stereo_stream(session, LiveStreamConfig::new(rate));
    let handle = LiveNspcHandle {
        inner,
        shared_sfx_flag,
    };
    (handle, stream)
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spc_file_to_bytes;
    use s_apu::SpcFile;

    /// Builds a clean-room mini N-SPC driver at `$0200` that optionally starts a
    /// looping music tone on Voice 0 and continuously polls CPUIO `$F4` for command
    /// `$18` (acknowledging `$F4` and keying Voice 1 from the bank mounted at `$2F00`).
    fn build_clean_room_driver_spc(play_music_voice0: bool) -> Vec<u8> {
        let mut spc = SpcFile {
            pc: 0x0200,
            ..SpcFile::default()
        };
        spc.dsp_regs[0x6C] = 0x20;

        // Place identical driver code at $0200..; toggle Voice 0 music via ARAM $0300.
        let mut code = Vec::new();
        // Configure DIR=$1E, MVOL=$7F/$7F, FLG=$20
        #[rustfmt::skip]
        code.extend_from_slice(&[
            0x8F, 0x5D, 0xF2, 0x8F, 0x1E, 0xF3,
            0x8F, 0x0C, 0xF2, 0x8F, 0x7F, 0xF3,
            0x8F, 0x1C, 0xF2, 0x8F, 0x7F, 0xF3,
            0x8F, 0x6C, 0xF2, 0x8F, 0x20, 0xF3,
        ]);
        // Check !$0300: if zero, skip Voice 0 music setup.
        code.extend_from_slice(&[0xE5, 0x00, 0x03, 0xF0, 0x00]);
        let beq_patch = code.len() - 1;
        let voice0_start = code.len();
        #[rustfmt::skip]
        code.extend_from_slice(&[
            0x8F, 0x00, 0xF2, 0x8F, 0x48, 0xF3, // V0VOLL
            0x8F, 0x01, 0xF2, 0x8F, 0x48, 0xF3, // V0VOLR
            0x8F, 0x02, 0xF2, 0x8F, 0x00, 0xF3, // V0PITCHL
            0x8F, 0x03, 0xF2, 0x8F, 0x08, 0xF3, // V0PITCHH
            0x8F, 0x04, 0xF2, 0x8F, 0x01, 0xF3, // V0SRCN = 1
            0x8F, 0x05, 0xF2, 0x8F, 0x00, 0xF3, // V0ADSR1 = 0 (GAIN)
            0x8F, 0x07, 0xF2, 0x8F, 0x7F, 0xF3, // V0GAIN = 7F
            0x8F, 0x4C, 0xF2, 0x8F, 0x01, 0xF3, // KON bit 0
        ]);
        let poll_off = code.len();
        code[beq_patch] = (poll_off - voice0_start) as u8;
        let poll_addr = 0x0200u16 + poll_off as u16;

        #[rustfmt::skip]
        code.extend_from_slice(&[
            // poll: MOV A, $F4 ; CMP A, #$18 ; BNE poll
            0xE4, 0xF4, 0x68, 0x18, 0xD0, 0xFA,
            // MOV $F4, A (acknowledge $18)
            0xC4, 0xF4,
            // Read SFX ID ($F5) -> X = id * 4 ; load pitch lo/hi from $2F00+X into $02/$03
            0xE4, 0xF5, 0x1C, 0x1C, 0x5D,
            0xF5, 0x00, 0x2F, 0xC4, 0x02,
            0xF5, 0x01, 0x2F, 0xC4, 0x03,
            // Read volume ($F7) into $04
            0xE4, 0xF7, 0xC4, 0x04,
            // Key on Voice 1 (SRCN=0, non-looping BRR at $4700)
            0x8F, 0x10, 0xF2, 0xFA, 0x04, 0xF3, // V1VOLL = $04
            0x8F, 0x11, 0xF2, 0xFA, 0x04, 0xF3, // V1VOLR = $04
            0x8F, 0x12, 0xF2, 0xFA, 0x02, 0xF3, // V1PITCHL
            0x8F, 0x13, 0xF2, 0xFA, 0x03, 0xF3, // V1PITCHH
            0x8F, 0x14, 0xF2, 0x8F, 0x00, 0xF3, // V1SRCN = 0
            0x8F, 0x15, 0xF2, 0x8F, 0x00, 0xF3, // V1ADSR1 = 0
            0x8F, 0x17, 0xF2, 0x8F, 0x7F, 0xF3, // V1GAIN = 7F
            0x8F, 0x4C, 0xF2, 0x8F, 0x02, 0xF3, // KON bit 1
            // wait_clear: MOV A, $F4 ; BNE wait_clear
            0xE4, 0xF4, 0xD0, 0xFC,
            0x8F, 0x00, 0xF4, // clear echo back on $F4
            0x5F, poll_addr as u8, (poll_addr >> 8) as u8, // JMP poll
        ]);

        spc.aram[0x0200..0x0200 + code.len()].copy_from_slice(&code);
        spc.aram[0x0300] = u8::from(play_music_voice0);

        // SRCN 0 -> 2-block non-looping SFX BRR at $4700.
        spc.aram[0x1E00..0x1E04].copy_from_slice(&[0x00, 0x47, 0x00, 0x47]);
        spc.aram[0x4700] = 11 << 4;
        spc.aram[0x4701..0x4709].copy_from_slice(&[0x6A, 0x6A, 0x6A, 0x6A, 0xA6, 0xA6, 0xA6, 0xA6]);
        spc.aram[0x4709] = (10 << 4) | 0x01;
        spc.aram[0x470A..0x4712].copy_from_slice(&[0x3D, 0x3D, 0x3D, 0x3D, 0xD3, 0xD3, 0xD3, 0xD3]);

        // SRCN 1 -> looping music BRR at $4900.
        spc.aram[0x1E04..0x1E08].copy_from_slice(&[0x00, 0x49, 0x00, 0x49]);
        spc.aram[0x4900] = (10 << 4) | 0x03;
        spc.aram[0x4901..0x4909].copy_from_slice(&[0x55, 0x55, 0x55, 0x55, 0xAA, 0xAA, 0xAA, 0xAA]);

        spc_file_to_bytes(&spc)
    }

    #[test]
    fn music_and_sfx_share_one_apu_and_acknowledge_back_to_back_commands() {
        let driver: Arc<[u8]> = build_clean_room_driver_spc(false).into();
        let song: Arc<[u8]> = build_clean_room_driver_spc(true).into();
        assert!(supports_shared_nspc_sfx(
            &song,
            &driver,
            DEFAULT_SFX_BANK_ARAM,
            DEFAULT_SFX_BANK_MAX_LEN
        ));

        let mut bank0 = vec![0u8; 32];
        bank0[2 * 4..2 * 4 + 2].copy_from_slice(&0x1000u16.to_le_bytes());
        let mut bank1 = vec![0u8; 32];
        bank1[4..6].copy_from_slice(&0x1800u16.to_le_bytes());
        let bank0: Arc<[u8]> = bank0.into();
        let bank1: Arc<[u8]> = bank1.into();

        // Baseline: music only on a single APU.
        let mut music_only = LiveNspcSession::new();
        music_only
            .load_music(&song, Some(&driver))
            .expect("load music");
        let mut warm = vec![0.0f32; 2_000 * 2];
        music_only.render_stereo(&mut warm);
        let mut baseline = vec![0.0f32; 2_048 * 2];
        music_only.render_stereo(&mut baseline);

        // Live shared session: same music + 3 back-to-back SFX across bank0 and bank1.
        let mut shared = LiveNspcSession::new();
        shared.load_music(&song, Some(&driver)).expect("load music");
        shared.render_stereo(&mut warm);
        assert!(shared.accepts_shared_bank_sfx());
        assert_eq!(shared.stats().active_voice_mask & 0x01, 0x01);

        shared
            .play_bank_sfx(
                Arc::clone(&driver),
                Arc::clone(&bank0),
                DEFAULT_SFX_BANK_ARAM,
                2,
                0x80,
                0x7F,
            )
            .expect("queue sfx 1");
        shared
            .play_bank_sfx(
                Arc::clone(&driver),
                Arc::clone(&bank0),
                DEFAULT_SFX_BANK_ARAM,
                2,
                0x80,
                0x60,
            )
            .expect("queue sfx 2");
        shared
            .play_bank_sfx(
                Arc::clone(&driver),
                Arc::clone(&bank1),
                DEFAULT_SFX_BANK_ARAM,
                1,
                0x80,
                0x7F,
            )
            .expect("queue sfx 3");

        let mut mixed = vec![0.0f32; 2_048 * 2];
        shared.render_stereo(&mut mixed);

        let stats = shared.stats();
        assert_eq!(stats.music_loads, 1);
        assert_eq!(stats.driver_boots, 0);
        assert_eq!(stats.bank_mounts, 2);
        assert_eq!(stats.sfx_queued, 3);
        assert_eq!(stats.sfx_sent, 3);
        assert_eq!(stats.sfx_acked, 3);
        assert_eq!(stats.sfx_timed_out, 0);
        assert_eq!(stats.shared_voice_sfx, 3);

        // Music Voice 0 stayed active throughout while SFX Voice 1 mixed into the output.
        assert!(shared.voice_states()[0].active);
        assert_ne!(
            mixed, baseline,
            "live SFX must audibly mix into the shared APU output"
        );
    }

    #[test]
    fn rejects_shared_sfx_when_song_sequence_overlaps_bank_region() {
        let driver = build_clean_room_driver_spc(false);
        let mut overlapping_song = build_clean_room_driver_spc(true);
        // Simulate a long song sequence extending into ARAM $2F00.
        overlapping_song[0x0100 + usize::from(DEFAULT_SFX_BANK_ARAM)] = 0x99;

        assert!(!supports_shared_nspc_sfx(
            &overlapping_song,
            &driver,
            DEFAULT_SFX_BANK_ARAM,
            DEFAULT_SFX_BANK_MAX_LEN
        ));

        let mut session = LiveNspcSession::new();
        session
            .load_music(&overlapping_song, Some(&driver))
            .expect("load overlapping song");
        assert!(!session.accepts_shared_bank_sfx());

        let bank: Arc<[u8]> = vec![0xAA; 32].into();
        session
            .play_bank_sfx(driver.into(), bank, DEFAULT_SFX_BANK_ARAM, 1, 0x80, 0x7F)
            .expect("ignored in music-only mode");
        let mut buf = vec![0.0f32; 256 * 2];
        session.render_stereo(&mut buf);
        assert_eq!(
            session.apu().cpu().aram[usize::from(DEFAULT_SFX_BANK_ARAM)],
            0x99,
            "overlapping song ARAM must never be overwritten by SFX bank"
        );
        assert_eq!(session.stats().bank_mounts, 0);
    }

    #[test]
    fn idle_session_boots_driver_once_and_streams_via_handle() {
        let driver: Arc<[u8]> = build_clean_room_driver_spc(false).into();
        let mut bank = vec![0u8; 32];
        bank[4..6].copy_from_slice(&0x1000u16.to_le_bytes());
        let bank: Arc<[u8]> = bank.into();

        let (handle, mut stream) = live_nspc_stream();
        assert!(handle.accepts_shared_bank_sfx());
        assert!(
            handle
                .play_bank_sfx(
                    Arc::clone(&driver),
                    Arc::clone(&bank),
                    DEFAULT_SFX_BANK_ARAM,
                    1,
                    0x80,
                    0x7F,
                )
                .is_ok()
        );

        let samples: Vec<f32> = (&mut stream).take(3_000 * 2).collect();
        let metrics = kit_audio::verify::analyze_stereo_pcm(&samples).expect("stereo frames");
        assert!(
            metrics.is_audible(0.05),
            "expected audible SFX from live stream, metrics={metrics:?}"
        );
    }

    #[test]
    fn live_nspc_session_render_is_invariant_across_callback_and_irregular_block_sizes() {
        let driver: Arc<[u8]> = build_clean_room_driver_spc(true).into();
        let mut bank = vec![0u8; 32];
        bank[4..6].copy_from_slice(&0x1000u16.to_le_bytes());
        let bank: Arc<[u8]> = bank.into();

        let rendered =
            kit_audio::verify::verify_block_size_invariance(3_000, &[1, 13, 127, 512, 513], || {
                let mut session = LiveNspcSession::new();
                session
                    .apply(LiveNspcCommand::LoadMusic {
                        spc_bytes: Arc::clone(&driver),
                        driver_spc: Some(Arc::clone(&driver)),
                    })
                    .unwrap();
                session
                    .apply(LiveNspcCommand::PlayBankSfx {
                        driver_spc: Arc::clone(&driver),
                        bank_bytes: Arc::clone(&bank),
                        bank_aram_addr: DEFAULT_SFX_BANK_ARAM,
                        sfx_id: 1,
                        pan: 0x80,
                        volume: 0x7F,
                    })
                    .unwrap();
                move |out: &mut [f32]| session.render_stereo(out)
            })
            .expect("LiveNspcSession::render_stereo must be block-size invariant");
        let metrics = kit_audio::verify::analyze_stereo_pcm(&rendered).expect("stereo frames");
        assert!(metrics.is_audible(0.05));
    }

    #[test]
    fn play_bank_sfx_rejects_oversized_overlapping_or_mismatched_driver_banks_and_reboots_idle_driver()
     {
        let driver_a: Arc<[u8]> = build_clean_room_driver_spc(false).into();
        let mut song = build_clean_room_driver_spc(true);
        // Mark custom address $5000 as belonging to song sequence data so $5000 overlaps song,
        // while default $2F00..$4700 stays clean and shared mode enables on load_music.
        song[0x0100 + 0x5000] ^= 0x5A;
        let song: Arc<[u8]> = song.into();

        let mut driver_b_vec = build_clean_room_driver_spc(false);
        driver_b_vec[0x0100 + DRIVER_SIGNATURE_START] ^= 0xFF;
        let driver_b: Arc<[u8]> = driver_b_vec.into();

        let mut session = LiveNspcSession::new();
        session
            .apply(LiveNspcCommand::LoadMusic {
                spc_bytes: Arc::clone(&song),
                driver_spc: Some(Arc::clone(&driver_a)),
            })
            .unwrap();
        assert!(session.accepts_shared_bank_sfx());

        // 1. Reject bank exceeding 64 KiB ARAM bounds (would previously silently truncate).
        let huge_bank: Arc<[u8]> = vec![0xAA; 0x200].into();
        session
            .play_bank_sfx(Arc::clone(&driver_a), huge_bank, 0xFF00, 1, 0x80, 0x7F)
            .unwrap();
        assert_eq!(session.stats().sfx_rejected, 1);
        assert_eq!(session.stats().sfx_queued, 0);

        // 2. Reject bank at custom address overlapping active music ARAM ($5000).
        let custom_bank: Arc<[u8]> = vec![0xBB; 32].into();
        session
            .play_bank_sfx(
                Arc::clone(&driver_a),
                Arc::clone(&custom_bank),
                0x5000,
                1,
                0x80,
                0x7F,
            )
            .unwrap();
        assert_eq!(session.stats().sfx_rejected, 2);
        assert_eq!(session.stats().sfx_queued, 0);

        // 3. Reject SFX with mismatched driver identity while music is active.
        session
            .play_bank_sfx(
                Arc::clone(&driver_b),
                Arc::clone(&custom_bank),
                DEFAULT_SFX_BANK_ARAM,
                1,
                0x80,
                0x7F,
            )
            .unwrap();
        assert_eq!(session.stats().sfx_rejected, 3);
        assert_eq!(session.stats().sfx_queued, 0);

        // 4. In idle mode, switching driver identity reboots the APU for the new driver.
        session.stop_music();
        session
            .play_bank_sfx(
                Arc::clone(&driver_a),
                Arc::clone(&custom_bank),
                DEFAULT_SFX_BANK_ARAM,
                1,
                0x80,
                0x7F,
            )
            .unwrap();
        assert_eq!(session.stats().driver_boots, 1);
        session
            .play_bank_sfx(
                Arc::clone(&driver_b),
                custom_bank,
                DEFAULT_SFX_BANK_ARAM,
                1,
                0x80,
                0x7F,
            )
            .unwrap();
        assert_eq!(session.stats().driver_boots, 2);
    }
}
