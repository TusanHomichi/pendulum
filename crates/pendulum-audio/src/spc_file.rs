use thiserror::Error;

/// Exact byte length of a standard SPC700 v0.30 snapshot file (`256 + 65536 + 128 + 128`).
pub const SPC_FILE_SIZE: usize = 66_048;

/// Magic 33-byte header prefix of an SPC700 v0.30 snapshot file.
pub const SPC_HEADER_MAGIC: &[u8; 33] = b"SNES-SPC700 Sound File Data v0.30";

/// Errors raised when parsing an `.spc` snapshot buffer.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SpcError {
    #[error("SPC snapshot too short: expected at least {SPC_FILE_SIZE} bytes, got {actual}")]
    InvalidLength { actual: usize },
    #[error("invalid SPC header magic")]
    InvalidMagic,
}

/// Parsed SPC700 v0.30 snapshot state (CPU registers, 64 KiB ARAM, 128 DSP registers, 64-byte extra RAM).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpcFile {
    pub pc: u16,
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub psw: u8,
    pub sp: u8,
    pub aram: Box<[u8; 65_536]>,
    pub dsp_regs: [u8; 128],
    pub extra_ram: [u8; 64],
    pub title: String,
}

impl Default for SpcFile {
    fn default() -> Self {
        Self {
            pc: 0x0200,
            a: 0,
            x: 0,
            y: 0,
            psw: 0x02,
            sp: 0xEF,
            aram: Box::new([0u8; 65_536]),
            dsp_regs: [0u8; 128],
            extra_ram: [0u8; 64],
            title: String::new(),
        }
    }
}

impl SpcFile {
    /// Parses a binary `.spc` v0.30 snapshot into structured CPU, ARAM, and S-DSP state.
    pub fn parse(bytes: &[u8]) -> Result<Self, SpcError> {
        if bytes.len() < SPC_FILE_SIZE {
            return Err(SpcError::InvalidLength {
                actual: bytes.len(),
            });
        }
        if &bytes[..SPC_HEADER_MAGIC.len()] != SPC_HEADER_MAGIC {
            return Err(SpcError::InvalidMagic);
        }

        let pc = u16::from_le_bytes([bytes[0x25], bytes[0x26]]);
        let a = bytes[0x27];
        let x = bytes[0x28];
        let y = bytes[0x29];
        let psw = bytes[0x2A];
        let sp = bytes[0x2B];

        let raw_title = &bytes[0x2E..0x4E];
        let title_end = raw_title
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(raw_title.len());
        let title = String::from_utf8_lossy(&raw_title[..title_end])
            .trim()
            .to_string();

        let mut aram = Box::new([0u8; 65_536]);
        aram.copy_from_slice(&bytes[0x0100..0x1_0100]);

        let mut dsp_regs = [0u8; 128];
        dsp_regs.copy_from_slice(&bytes[0x1_0100..0x1_0180]);

        let mut extra_ram = [0u8; 64];
        extra_ram.copy_from_slice(&bytes[0x1_01C0..0x1_0200]);

        Ok(Self {
            pc,
            a,
            x,
            y,
            psw,
            sp,
            aram,
            dsp_regs,
            extra_ram,
            title,
        })
    }

    /// Serializes this snapshot into a standard 66,048-byte SPC700 v0.30 file.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![0u8; SPC_FILE_SIZE];
        out[..SPC_HEADER_MAGIC.len()].copy_from_slice(SPC_HEADER_MAGIC);
        out[0x21..0x25].copy_from_slice(&[0x1A, 0x1A, 0x1A, 30]);
        out[0x25..0x27].copy_from_slice(&self.pc.to_le_bytes());
        out[0x27] = self.a;
        out[0x28] = self.x;
        out[0x29] = self.y;
        out[0x2A] = self.psw;
        out[0x2B] = self.sp;

        let title_bytes = self.title.as_bytes();
        let copy_len = title_bytes.len().min(32);
        out[0x2E..0x2E + copy_len].copy_from_slice(&title_bytes[..copy_len]);

        out[0x0100..0x1_0100].copy_from_slice(self.aram.as_slice());
        out[0x1_0100..0x1_0180].copy_from_slice(&self.dsp_regs);
        out[0x1_01C0..0x1_0200].copy_from_slice(&self.extra_ram);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_spc_snapshot_fields() {
        let mut file = SpcFile {
            pc: 0x0456,
            a: 0x12,
            x: 0x34,
            y: 0x56,
            psw: 0x82,
            sp: 0xE8,
            title: "Sandbox Square".to_string(),
            ..SpcFile::default()
        };
        file.aram[0x0456] = 0x5F;
        file.dsp_regs[0x0C] = 0x7F;
        file.dsp_regs[0x5D] = 0x1E;
        file.extra_ram[0] = 0xAA;
        file.extra_ram[63] = 0x55;

        let encoded = file.to_bytes();
        assert_eq!(encoded.len(), SPC_FILE_SIZE);

        let decoded = SpcFile::parse(&encoded).expect("parse roundtrip spc");
        assert_eq!(decoded, file);
    }

    #[test]
    fn rejects_short_buffer_and_bad_magic() {
        assert_eq!(
            SpcFile::parse(&[0u8; 1024]),
            Err(SpcError::InvalidLength { actual: 1024 })
        );
        let mut bad = vec![0u8; SPC_FILE_SIZE];
        bad[..4].copy_from_slice(b"NOPE");
        assert_eq!(SpcFile::parse(&bad), Err(SpcError::InvalidMagic));
    }
}
