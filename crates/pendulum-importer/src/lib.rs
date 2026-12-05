pub mod lzss;
pub mod rom;

pub use lzss::{LzssError, decompress_lzss};
pub use rom::{HIROM_4MB_SIZE, RomError, RomImage, RomInfo, SMC_HEADER_SIZE};

use pendulum_schema::PackManifest;

/// Constructs the manifest metadata for a locally extracted `base` content pack.
pub fn base_pack_manifest(info: &RomInfo) -> PackManifest {
    PackManifest {
        id: "base".to_string(),
        name: "Extracted Base Campaign".to_string(),
        version: "0.1.0".to_string(),
        author: "User-Supplied ROM".to_string(),
        description: format!(
            "Locally extracted base pack (ROM checksum 0x{:04X}, sha256 {}...).",
            info.rom_checksum,
            &info.sha256[..12.min(info.sha256.len())]
        ),
        schema_version: 1,
        replaces_base: false,
        dependencies: Vec::new(),
        entry_map: None,
        entry_spawn: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_base_pack_manifest_from_rom_info() {
        let info = RomInfo {
            had_smc_header: false,
            sha256: "0123456789abcdef0123456789abcdef".to_string(),
            internal_title: "TEST".to_string(),
            rom_checksum: 0x1234,
            rom_complement: 0xEDCB,
        };
        let manifest = base_pack_manifest(&info);
        let json = serde_json::to_string(&manifest).expect("serialize manifest");
        assert!(json.contains("\"id\":\"base\""));
        assert!(json.contains("0x1234"));
    }
}
