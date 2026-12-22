//! Thin adapter binding Pendulum's [`SpcSynthesizer`] contract onto the shared
//! clean-room [`s_apu`] crate (`SnesApu`, `Spc700`, `Dsp`, `SpcFile`).

use s_apu::{
    Dsp, OutputFilter, ResampleMode, SPC_FILE_SIZE, SnesApu, Spc700, SpcError, SpcFile,
    decode_brr_into,
};

use crate::SpcSynthesizer;

/// Serializes a `#![no_std]` [`SpcFile`] snapshot into an owned 66,048-byte `.spc` buffer.
pub fn spc_file_to_bytes(file: &SpcFile) -> Vec<u8> {
    let mut out = vec![0u8; SPC_FILE_SIZE];
    file.write_into(&mut out)
        .expect("allocated buffer matches SPC_FILE_SIZE");
    out
}

/// Decodes a sequence of 9-byte SNES BRR ADPCM blocks into 16-bit signed PCM samples.
pub fn decode_brr_sample(brr_bytes: &[u8]) -> Vec<i16> {
    let mut out = vec![0i16; (brr_bytes.len() / 9) * 16];
    let written = decode_brr_into(brr_bytes, &mut out);
    out.truncate(written);
    out
}

/// Complete SNES audio subsystem adapter backed by [`s_apu::SnesApu`].
#[derive(Debug, Clone)]
pub struct SpcApu {
    inner: SnesApu,
    playing: bool,
}

impl Default for SpcApu {
    fn default() -> Self {
        Self::new()
    }
}

impl SpcApu {
    /// Creates an APU in its power-on state (clean-room IPL ROM active, S-DSP muted).
    pub fn new() -> Self {
        Self {
            inner: SnesApu::new(),
            playing: false,
        }
    }

    /// Creates an APU initialized directly from an `.spc` v0.30 snapshot buffer.
    pub fn from_spc_bytes(bytes: &[u8]) -> Result<Self, SpcError> {
        let inner = SnesApu::from_spc_bytes(bytes)?;
        Ok(Self {
            inner,
            playing: true,
        })
    }

    /// Selects the resampling mode for [`Self::render_stereo_at_rate`].
    #[must_use]
    pub fn with_resample_mode(mut self, mode: ResampleMode) -> Self {
        self.inner.set_resample_mode(mode);
        self
    }

    /// Selects the optional analog output filter for [`Self::render_stereo_at_rate`].
    #[must_use]
    pub fn with_output_filter(mut self, filter: OutputFilter) -> Self {
        self.inner.set_output_filter(filter);
        self
    }

    /// Read-only access to the underlying [`SnesApu`].
    pub fn inner(&self) -> &SnesApu {
        &self.inner
    }

    /// Mutable access to the underlying [`SnesApu`].
    pub fn inner_mut(&mut self) -> &mut SnesApu {
        &mut self.inner
    }

    /// Read-only access to the S-SMP (SPC700 CPU, timers, ARAM).
    pub fn cpu(&self) -> &Spc700 {
        self.inner.cpu()
    }

    /// Mutable access to the S-SMP (SPC700 CPU, timers, ARAM).
    pub fn cpu_mut(&mut self) -> &mut Spc700 {
        self.inner.cpu_mut()
    }

    /// Read-only access to the S-DSP synthesizer.
    pub fn dsp(&self) -> &Dsp {
        self.inner.dsp()
    }

    /// Mutable access to the S-DSP synthesizer.
    pub fn dsp_mut(&mut self) -> &mut Dsp {
        self.inner.dsp_mut()
    }

    /// Writes a byte from the main CPU into APU I/O port `0..4` (`$2140..$2143`).
    pub fn write_cpu_port(&mut self, port: usize, value: u8) {
        self.inner.write_cpu_port(port, value);
    }

    /// Reads a byte written by the SPC700 to APU I/O port `0..4` (`$2140..$2143`).
    pub fn read_cpu_port(&self, port: usize) -> u8 {
        self.inner.read_cpu_port(port)
    }

    /// Renders stereo interleaved `f32` frames at `sample_rate_hz` using the active
    /// [`ResampleMode`] and [`OutputFilter`].
    pub fn render_stereo_at_rate(&mut self, sample_rate_hz: u32, interleaved_out: &mut [f32]) {
        if !self.playing {
            interleaved_out.fill(0.0);
            return;
        }
        let frames = interleaved_out.len() / 2;
        const CHUNK_FRAMES: usize = 256;
        let mut chunk = [[0.0f32; 2]; CHUNK_FRAMES];
        let mut offset = 0usize;
        while offset < frames {
            let take = (frames - offset).min(CHUNK_FRAMES);
            self.inner
                .render_stereo_f32(sample_rate_hz, &mut chunk[..take]);
            for (i, [l, r]) in chunk[..take].iter().enumerate() {
                let idx = (offset + i) * 2;
                interleaved_out[idx] = *l;
                interleaved_out[idx + 1] = *r;
            }
            offset += take;
        }
        if !interleaved_out.len().is_multiple_of(2)
            && let Some(last) = interleaved_out.last_mut()
        {
            *last = 0.0;
        }
    }
}

impl SpcSynthesizer for SpcApu {
    fn load_spc(&mut self, spc_bytes: &[u8]) -> Result<(), String> {
        self.inner
            .load_spc(spc_bytes)
            .map_err(|err| err.to_string())?;
        self.playing = true;
        Ok(())
    }

    fn render_stereo(&mut self, interleaved_out: &mut [f32]) {
        if !self.playing {
            interleaved_out.fill(0.0);
            return;
        }
        let frames = interleaved_out.len() / 2;
        const CHUNK_FRAMES: usize = 256;
        let mut chunk = [[0i16; 2]; CHUNK_FRAMES];
        let mut offset = 0usize;
        while offset < frames {
            let take = (frames - offset).min(CHUNK_FRAMES);
            self.inner.clock_native_samples(&mut chunk[..take]);
            for (i, &[l, r]) in chunk[..take].iter().enumerate() {
                let idx = (offset + i) * 2;
                interleaved_out[idx] = f32::from(l) / 32_768.0;
                interleaved_out[idx + 1] = f32::from(r) / 32_768.0;
            }
            offset += take;
        }
        if !interleaved_out.len().is_multiple_of(2)
            && let Some(last) = interleaved_out.last_mut()
        {
            *last = 0.0;
        }
    }

    fn stop(&mut self) {
        self.playing = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apu_synthesizes_non_silent_stereo_and_supports_host_rate_resampling() {
        let mut spc = SpcFile {
            pc: 0x0200,
            ..SpcFile::default()
        };
        spc.aram[0x0200..0x0202].copy_from_slice(&[0x2F, 0xFE]); // BRA -2
        spc.aram[0x1E00..0x1E04].copy_from_slice(&[0x00, 0x20, 0x00, 0x20]);
        spc.aram[0x2000] = (11 << 4) | 0x03;
        spc.aram[0x2001..0x2009].copy_from_slice(&[0x6A, 0x6A, 0x6A, 0x6A, 0xA6, 0xA6, 0xA6, 0xA6]);
        spc.dsp_regs[0x5D] = 0x1E;
        spc.dsp_regs[0x0C] = 0x7F;
        spc.dsp_regs[0x1C] = 0x7F;
        spc.dsp_regs[0x6C] = 0x20;
        spc.dsp_regs[0x00] = 0x7F;
        spc.dsp_regs[0x01] = 0x7F;
        spc.dsp_regs[0x02] = 0x00;
        spc.dsp_regs[0x03] = 0x10;
        spc.dsp_regs[0x04] = 0x00;
        spc.dsp_regs[0x05] = 0xFF;
        spc.dsp_regs[0x06] = 0xE0;
        spc.dsp_regs[0x4C] = 0x01;

        let bytes = spc_file_to_bytes(&spc);
        let mut apu = SpcApu::from_spc_bytes(&bytes).expect("boot spc apu");
        let mut buf = vec![0.0f32; 512 * 2];
        apu.render_stereo(&mut buf);
        let peak = buf.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(peak > 0.05, "expected audible native output, peak={peak}");

        let mut apu_48k = SpcApu::from_spc_bytes(&bytes)
            .expect("boot spc apu")
            .with_resample_mode(ResampleMode::BandLimited)
            .with_output_filter(OutputFilter::SnesAnalog);
        let mut buf_48k = vec![0.0f32; 768 * 2];
        apu_48k.render_stereo_at_rate(48_000, &mut buf_48k);
        let peak_48k = buf_48k.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            peak_48k > 0.05,
            "expected audible 48kHz output, peak={peak_48k}"
        );

        apu.stop();
        apu.render_stereo(&mut buf);
        assert!(buf.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn decode_brr_sample_stops_at_end_block() {
        let mut brr = [0u8; 18];
        brr[0] = 11 << 4;
        brr[1..9].copy_from_slice(&[0x6A; 8]);
        brr[9] = (10 << 4) | 0x01;
        brr[10..18].copy_from_slice(&[0x3D; 8]);
        let decoded = decode_brr_sample(&brr);
        assert_eq!(decoded.len(), 32);
        assert!(decoded.iter().any(|&s| s != 0));
    }
}
