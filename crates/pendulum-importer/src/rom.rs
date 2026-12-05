use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use thiserror::Error;

/// Unheadered 32-megabit (4 MiB) SNES HiROM payload length.
pub const HIROM_4MB_SIZE: usize = 4 * 1024 * 1024;
/// Optional legacy SMC copier header prefix size.
pub const SMC_HEADER_SIZE: usize = 512;
/// Standard SNES HiROM internal header offset (`$00FFC0`).
const HIROM_HEADER_OFFSET: usize = 0xFFC0;

/// Verified SHA-256 digest of the unheadered US v1.0 4 MiB HiROM image.
pub const US_V1_SHA256: &str = "06d1c2b06b716052c5596aaa0c2e5632a027fee1a9a28439e509f813c30829a9";
/// Expected SNES internal header checksum for the verified US v1.0 image.
pub const US_V1_CHECKSUM: u16 = 0x788C;
/// Expected SNES internal header complement for the verified US v1.0 image.
pub const US_V1_COMPLEMENT: u16 = 0x8773;

#[derive(Debug, Error)]
pub enum RomError {
    #[error("failed to read ROM {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "unsupported ROM size {actual} bytes (expected 4 MiB unheadered or +512-byte SMC header)"
    )]
    UnsupportedSize { actual: usize },
    #[error("ROM read out of bounds at offset 0x{offset:06X} (len {len})")]
    OutOfBounds { offset: usize, len: usize },
    #[error("invalid HiROM SNES address 0x{addr:06X}")]
    InvalidSnesAddress { addr: u32 },
    #[error(
        "unsupported ROM SHA-256 {sha256} (expected verified US v1.0 4 MiB HiROM; pass --allow-unverified to bypass)"
    )]
    UnsupportedRomProfile { sha256: String },
}

/// Verified metadata extracted from a user-supplied 4 MiB SNES HiROM image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RomInfo {
    pub had_smc_header: bool,
    pub sha256: String,
    pub internal_title: String,
    pub map_mode: u8,
    pub rom_checksum: u16,
    pub rom_complement: u16,
    pub computed_checksum: u16,
    pub checksum_valid: bool,
    pub is_known_us_v1: bool,
}

impl RomInfo {
    /// Formats a human-readable verification report for CLI display.
    pub fn format_report(&self) -> String {
        let profile = if self.is_known_us_v1 {
            "US v1.0 (verified)"
        } else {
            "Unknown (unverified)"
        };
        format!(
            "Title:          {}\nSMC header:     {}\nMap mode:       0x{:02X}\nChecksum:       0x{:04X} (complement 0x{:04X}, computed 0x{:04X})\nChecksum valid: {}\nSHA-256:        {}\nProfile:        {profile}",
            self.internal_title,
            self.had_smc_header,
            self.map_mode,
            self.rom_checksum,
            self.rom_complement,
            self.computed_checksum,
            self.checksum_valid,
            self.sha256,
        )
    }
}

/// Loaded, header-stripped 4 MiB HiROM image kept strictly in memory.
#[derive(Debug, Clone)]
pub struct RomImage {
    bytes: Vec<u8>,
    info: RomInfo,
}

impl RomImage {
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, RomError> {
        let path = path.as_ref();
        let raw = fs::read(path).map_err(|source| RomError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_bytes(raw)
    }

    pub fn from_bytes(raw: Vec<u8>) -> Result<Self, RomError> {
        let (had_smc_header, bytes) = match raw.len() {
            HIROM_4MB_SIZE => (false, raw),
            len if len == HIROM_4MB_SIZE + SMC_HEADER_SIZE => {
                (true, raw[SMC_HEADER_SIZE..].to_vec())
            }
            actual => return Err(RomError::UnsupportedSize { actual }),
        };

        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let digest = hasher.finalize();
        let sha256: String = digest.iter().map(|b| format!("{b:02x}")).collect();

        let title_bytes = &bytes[HIROM_HEADER_OFFSET..HIROM_HEADER_OFFSET + 21];
        let internal_title = String::from_utf8_lossy(title_bytes).trim().to_string();
        let map_mode = bytes[HIROM_HEADER_OFFSET + 21];
        let rom_complement = u16::from_le_bytes([
            bytes[HIROM_HEADER_OFFSET + 28],
            bytes[HIROM_HEADER_OFFSET + 29],
        ]);
        let rom_checksum = u16::from_le_bytes([
            bytes[HIROM_HEADER_OFFSET + 30],
            bytes[HIROM_HEADER_OFFSET + 31],
        ]);
        let computed_checksum = bytes
            .iter()
            .fold(0u16, |acc, &b| acc.wrapping_add(u16::from(b)));
        let checksum_valid =
            (rom_checksum ^ rom_complement) == 0xFFFF && computed_checksum == rom_checksum;
        let is_known_us_v1 = sha256 == US_V1_SHA256;

        Ok(Self {
            bytes,
            info: RomInfo {
                had_smc_header,
                sha256,
                internal_title,
                map_mode,
                rom_checksum,
                rom_complement,
                computed_checksum,
                checksum_valid,
                is_known_us_v1,
            },
        })
    }

    pub fn info(&self) -> &RomInfo {
        &self.info
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Translates a 24-bit SNES HiROM address into a 0-based file offset.
    pub const fn snes_to_file_offset(addr24: u32) -> Option<usize> {
        let bank = ((addr24 >> 16) & 0xFF) as u8;
        let off = (addr24 & 0xFFFF) as usize;
        match bank {
            0xC0..=0xFF => Some((((bank - 0xC0) as usize) << 16) | off),
            0x40..=0x7D => Some((((bank - 0x40) as usize) << 16) | off),
            0x00..=0x3F | 0x80..=0xBF if off >= 0x8000 => {
                Some((((bank & 0x3F) as usize) << 16) | off)
            }
            _ => None,
        }
    }

    pub fn slice(&self, offset: usize, len: usize) -> Result<&[u8], RomError> {
        let end = offset
            .checked_add(len)
            .ok_or(RomError::OutOfBounds { offset, len })?;
        self.bytes
            .get(offset..end)
            .ok_or(RomError::OutOfBounds { offset, len })
    }

    pub fn read_u8(&self, offset: usize) -> Result<u8, RomError> {
        self.bytes
            .get(offset)
            .copied()
            .ok_or(RomError::OutOfBounds { offset, len: 1 })
    }

    pub fn read_u16(&self, offset: usize) -> Result<u16, RomError> {
        let buf = self.slice(offset, 2)?;
        Ok(u16::from_le_bytes([buf[0], buf[1]]))
    }

    pub fn read_u24(&self, offset: usize) -> Result<u32, RomError> {
        let buf = self.slice(offset, 3)?;
        Ok(u32::from(buf[0]) | (u32::from(buf[1]) << 8) | (u32::from(buf[2]) << 16))
    }

    pub fn read_snes_ptr24(&self, offset: usize) -> Result<usize, RomError> {
        let addr = self.read_u24(offset)?;
        Self::snes_to_file_offset(addr).ok_or(RomError::InvalidSnesAddress { addr })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_rom() -> Vec<u8> {
        let mut payload = vec![0u8; HIROM_4MB_SIZE];
        let title = b"PENDULUM TEST ROM    ";
        payload[HIROM_HEADER_OFFSET..HIROM_HEADER_OFFSET + 21].copy_from_slice(title);
        payload[HIROM_HEADER_OFFSET + 21] = 0x31;

        // Compute checksum after setting initial zeroed checksum/complement slots.
        let sum_without_hdr: u16 = payload
            .iter()
            .fold(0u16, |acc, &b| acc.wrapping_add(u16::from(b)));
        // Adding complement + checksum adds (0xFF + 0xFF) = 0x1FE since sum of complement + checksum is 0xFFFF.
        let checksum = sum_without_hdr.wrapping_add(0x01FE);
        let complement = !checksum;
        payload[HIROM_HEADER_OFFSET + 28..HIROM_HEADER_OFFSET + 30]
            .copy_from_slice(&complement.to_le_bytes());
        payload[HIROM_HEADER_OFFSET + 30..HIROM_HEADER_OFFSET + 32]
            .copy_from_slice(&checksum.to_le_bytes());
        payload
    }

    #[test]
    fn strips_optional_smc_header_and_validates_hirom_checksum() {
        let payload = build_synthetic_rom();

        let unheadered = RomImage::from_bytes(payload.clone()).expect("unheadered");
        assert!(!unheadered.info().had_smc_header);
        assert_eq!(unheadered.info().internal_title, "PENDULUM TEST ROM");
        assert_eq!(unheadered.info().map_mode, 0x31);
        assert!(unheadered.info().checksum_valid);
        assert!(!unheadered.info().is_known_us_v1);

        let mut headered_raw = vec![0xFFu8; SMC_HEADER_SIZE];
        headered_raw.extend_from_slice(&payload);
        let headered = RomImage::from_bytes(headered_raw).expect("headered");
        assert!(headered.info().had_smc_header);
        assert_eq!(headered.info().sha256, unheadered.info().sha256);
    }

    #[test]
    fn maps_hirom_addresses_and_rejects_invalid_reads() {
        assert_eq!(RomImage::snes_to_file_offset(0xC0_0000), Some(0));
        assert_eq!(RomImage::snes_to_file_offset(0xF6_24C0), Some(0x36_24C0));
        assert_eq!(RomImage::snes_to_file_offset(0x7E_0000), None);
        assert_eq!(RomImage::snes_to_file_offset(0x00_8000), Some(0x00_8000));
        assert_eq!(RomImage::snes_to_file_offset(0x00_7FFF), None);

        let mut payload = build_synthetic_rom();
        payload[0x10..0x13].copy_from_slice(&[0xC0, 0x24, 0xF6]);
        let rom = RomImage::from_bytes(payload).expect("valid rom");

        assert_eq!(rom.read_snes_ptr24(0x10).expect("ptr24"), 0x36_24C0);
        assert!(matches!(
            rom.read_u16(HIROM_4MB_SIZE - 1),
            Err(RomError::OutOfBounds { .. })
        ));
    }

    #[test]
    fn rejects_invalid_rom_sizes() {
        assert!(matches!(
            RomImage::from_bytes(vec![0u8; 1024]),
            Err(RomError::UnsupportedSize { actual: 1024 })
        ));
    }
}
