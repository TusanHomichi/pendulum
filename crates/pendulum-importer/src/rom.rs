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
}

/// Verified metadata extracted from a user-supplied 4 MiB SNES HiROM image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RomInfo {
    pub had_smc_header: bool,
    pub sha256: String,
    pub internal_title: String,
    pub rom_checksum: u16,
    pub rom_complement: u16,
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
        let sha256 = digest.iter().map(|b| format!("{b:02x}")).collect();

        let title_bytes = &bytes[HIROM_HEADER_OFFSET..HIROM_HEADER_OFFSET + 21];
        let internal_title = String::from_utf8_lossy(title_bytes).trim().to_string();
        let rom_complement = u16::from_le_bytes([
            bytes[HIROM_HEADER_OFFSET + 28],
            bytes[HIROM_HEADER_OFFSET + 29],
        ]);
        let rom_checksum = u16::from_le_bytes([
            bytes[HIROM_HEADER_OFFSET + 30],
            bytes[HIROM_HEADER_OFFSET + 31],
        ]);

        Ok(Self {
            bytes,
            info: RomInfo {
                had_smc_header,
                sha256,
                internal_title,
                rom_checksum,
                rom_complement,
            },
        })
    }

    pub fn info(&self) -> &RomInfo {
        &self.info
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_optional_smc_header_and_reads_hirom_title() {
        let mut payload = vec![0u8; HIROM_4MB_SIZE];
        let title = b"PENDULUM TEST ROM    ";
        payload[HIROM_HEADER_OFFSET..HIROM_HEADER_OFFSET + 21].copy_from_slice(title);
        payload[HIROM_HEADER_OFFSET + 28..HIROM_HEADER_OFFSET + 30]
            .copy_from_slice(&0xAA55u16.to_le_bytes());
        payload[HIROM_HEADER_OFFSET + 30..HIROM_HEADER_OFFSET + 32]
            .copy_from_slice(&0x55AAu16.to_le_bytes());

        let unheadered = RomImage::from_bytes(payload.clone()).expect("unheadered");
        assert!(!unheadered.info().had_smc_header);
        assert_eq!(unheadered.info().internal_title, "PENDULUM TEST ROM");
        assert_eq!(unheadered.info().rom_checksum, 0x55AA);

        let mut headered_raw = vec![0xFFu8; SMC_HEADER_SIZE];
        headered_raw.extend_from_slice(&payload);
        let headered = RomImage::from_bytes(headered_raw).expect("headered");
        assert!(headered.info().had_smc_header);
        assert_eq!(headered.info().sha256, unheadered.info().sha256);
    }

    #[test]
    fn rejects_invalid_rom_sizes() {
        assert!(matches!(
            RomImage::from_bytes(vec![0u8; 1024]),
            Err(RomError::UnsupportedSize { actual: 1024 })
        ));
    }
}
