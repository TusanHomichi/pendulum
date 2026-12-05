use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use thiserror::Error;

use crate::base_pack_manifest;
use crate::graphics::{GraphicsError, extract_location_palettes, extract_sprite_palettes};
use crate::lzss::LzssError;
use crate::rom::{RomError, RomImage};
use crate::tables::{
    extract_characters, extract_enemies, extract_items, extract_shops, extract_techs,
};
use crate::text::{SubstringDictionary, extract_dialogue_tables};

#[derive(Debug, Error)]
pub enum ImportError {
    #[error(transparent)]
    Rom(#[from] RomError),
    #[error(transparent)]
    Lzss(#[from] LzssError),
    #[error(transparent)]
    Graphics(#[from] GraphicsError),
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("JSON serialization failed for {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Configuration flags controlling ROM verification and base-pack generation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportOptions {
    pub allow_unverified: bool,
}

/// Record counts emitted by [`export_base_pack`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportSummary {
    pub characters: usize,
    pub enemies: usize,
    pub techs: usize,
    pub items: usize,
    pub shops: usize,
    pub dialogue_tables: usize,
    pub dialogue_entries: usize,
    pub location_palettes: usize,
    pub sprite_palettes: usize,
}

/// Extracts palettes, RPG tables, and dialogue from `rom` into a Pendulum content pack at `out_dir`.
pub fn export_base_pack(
    rom: &RomImage,
    out_dir: &Path,
    options: ExportOptions,
) -> Result<ExportSummary, ImportError> {
    if !options.allow_unverified && !rom.info().is_known_us_v1 {
        return Err(ImportError::Rom(RomError::UnsupportedRomProfile {
            sha256: rom.info().sha256.clone(),
        }));
    }

    let dict = SubstringDictionary::load_from_rom(rom)?;
    let characters = extract_characters(rom)?;
    let enemies = extract_enemies(rom)?;
    let techs = extract_techs(rom, &dict)?;
    let items = extract_items(rom, &dict)?;
    let shops = extract_shops(rom)?;
    let dialogue_tables = extract_dialogue_tables(rom, &dict)?;
    let location_palettes = extract_location_palettes(rom)?;
    let sprite_palettes = extract_sprite_palettes(rom)?;

    let data_dir = out_dir.join("data");
    let dialogue_dir = data_dir.join("dialogue");
    let palettes_dir = out_dir.join("assets").join("palettes");
    create_dir(&data_dir)?;
    reset_dir(&dialogue_dir)?;
    reset_dir(&palettes_dir)?;

    write_json(&out_dir.join("pack.json"), &base_pack_manifest(rom.info()))?;
    write_json(&data_dir.join("characters.json"), &characters)?;
    write_json(&data_dir.join("enemies.json"), &enemies)?;
    write_json(&data_dir.join("techs.json"), &techs)?;
    write_json(&data_dir.join("items.json"), &items)?;
    write_json(&data_dir.join("shops.json"), &shops)?;

    let mut dialogue_entries = 0usize;
    for (stem, table) in &dialogue_tables {
        dialogue_entries += table.0.len();
        write_json(&dialogue_dir.join(format!("{stem}.json")), table)?;
    }

    for palette in location_palettes.iter().chain(sprite_palettes.iter()) {
        write_json(&palettes_dir.join(format!("{}.json", palette.id)), palette)?;
    }

    Ok(ExportSummary {
        characters: characters.0.len(),
        enemies: enemies.0.len(),
        techs: techs.0.len(),
        items: items.0.len(),
        shops: shops.0.len(),
        dialogue_tables: dialogue_tables.len(),
        dialogue_entries,
        location_palettes: location_palettes.len(),
        sprite_palettes: sprite_palettes.len(),
    })
}

fn create_dir(path: &Path) -> Result<(), ImportError> {
    fs::create_dir_all(path).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn reset_dir(path: &Path) -> Result<(), ImportError> {
    if path.exists() {
        fs::remove_dir_all(path).map_err(|source| ImportError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    create_dir(path)
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), ImportError> {
    let mut text = serde_json::to_string_pretty(value).map_err(|source| ImportError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    text.push('\n');
    fs::write(path, text).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use pendulum_core::ContentStack;

    use super::*;
    use crate::rom::HIROM_4MB_SIZE;

    fn encode_ascii(s: &str) -> Vec<u8> {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' => 0xA0 + (b - b'A'),
                b'a'..=b'z' => 0xBA + (b - b'a'),
                b'0'..=b'9' => 0xD4 + (b - b'0'),
                b'!' => 0xDE,
                b' ' => 0xEF,
                _ => 0xEF,
            })
            .collect()
    }

    fn build_synthetic_export_rom() -> RomImage {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // Substring dict at 0x1EFA00 -> 128 entries pointing to empty/single char at 0x1EFB00.
        bytes[0x1E_FB00] = 1;
        bytes[0x1E_FB01] = 0xEF;
        for i in 0..128 {
            bytes[0x1E_FA00 + i * 2..0x1E_FA00 + i * 2 + 2]
                .copy_from_slice(&0xFB00u16.to_le_bytes());
        }

        // Character 0 & Item 1 & Enemy 0 & Shop 0.
        let pc0 = 0x0C_0000;
        bytes[pc0 + 3..pc0 + 5].copy_from_slice(&50u16.to_le_bytes());
        bytes[pc0 + 18] = 1;
        let hero = encode_ascii("Hero");
        bytes[0x1B_006E..0x1B_006E + hero.len()].copy_from_slice(&hero);

        let item1 = 0x0C_0B5E + 11;
        bytes[item1] = 0x20;
        let sword = encode_ascii("Sword");
        bytes[item1 + 1..item1 + 1 + sword.len()].copy_from_slice(&sword);

        let enemy0 = 0x0C_6500;
        let slime = encode_ascii("Slime");
        bytes[enemy0..enemy0 + slime.len()].copy_from_slice(&slime);
        bytes[0x0C_4700..0x0C_4702].copy_from_slice(&40u16.to_le_bytes());

        bytes[0x0C_2C6D..0x0C_2C6F].copy_from_slice(&0x2C9Du16.to_le_bytes());
        bytes[0x0C_2C9D..0x0C_2C9F].copy_from_slice(&[0x01, 0x00]);

        // One synthetic LZSS event (location 0 -> event 0 -> ptr 0xF70000 -> file 0x370000)
        // referencing dialogue table 0xF80000 (file 0x380000).
        bytes[0x3C_F9F0..0x3C_F9F3].copy_from_slice(&[0x00, 0x00, 0xF7]);
        // Event uncompressed payload: num_objects=0 (1 byte) + 0xB8 0x00 0x00 0xF8 + padding (8 bytes for 1 LZSS group).
        let ev_payload = [0x00u8, 0xB8, 0x00, 0x00, 0xF8, 0x00, 0x00, 0x00];
        let mut lzss = Vec::new();
        lzss.extend_from_slice(&(1u16 + ev_payload.len() as u16).to_le_bytes());
        lzss.push(0x00); // all 8 bits literals
        lzss.extend_from_slice(&ev_payload);
        lzss.push(0x00); // terminator
        bytes[0x37_0000..0x37_0000 + lzss.len()].copy_from_slice(&lzss);

        // Dialogue table at 0x380000: 2 entries -> ptr0 = 0x0004, ptr1 = 0x000A.
        bytes[0x38_0000..0x38_0002].copy_from_slice(&0x0004u16.to_le_bytes());
        bytes[0x38_0002..0x38_0004].copy_from_slice(&0x000Au16.to_le_bytes());
        let d0 = encode_ascii("Hi!");
        bytes[0x38_0004..0x38_0004 + d0.len()].copy_from_slice(&d0);
        bytes[0x38_0004 + d0.len()] = 0x00;
        let d1 = encode_ascii("Bye!");
        bytes[0x38_000A..0x38_000A + d1.len()].copy_from_slice(&d1);
        bytes[0x38_000A + d1.len()] = 0x00;

        RomImage::from_bytes(bytes).expect("synthetic export rom")
    }

    #[test]
    fn unverified_rom_is_rejected_by_default_and_roundtrips_through_vfs_when_allowed() {
        let rom = build_synthetic_export_rom();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let out_dir = std::env::temp_dir().join(format!("pendulum-import-{nanos}"));

        assert!(matches!(
            export_base_pack(&rom, &out_dir, ExportOptions::default()),
            Err(ImportError::Rom(RomError::UnsupportedRomProfile { .. }))
        ));

        let summary = export_base_pack(
            &rom,
            &out_dir,
            ExportOptions {
                allow_unverified: true,
            },
        )
        .expect("export synthetic pack");

        assert_eq!(summary.characters, 7);
        assert_eq!(summary.items, 1);
        assert_eq!(summary.techs, 116);
        assert_eq!(summary.enemies, 1);
        assert_eq!(summary.shops, 1);
        assert_eq!(summary.dialogue_tables, 1);
        assert_eq!(summary.dialogue_entries, 2);
        assert_eq!(summary.location_palettes, 88);
        assert_eq!(summary.sprite_palettes, 256);

        let sandbox_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&sandbox_dir, &out_dir]).expect("mount exported pack");
        let db = stack.load_database().expect("load exported database");

        assert!(db.characters.contains_key("pc_0"));
        assert!(db.items.contains_key("item_001"));
        assert!(db.techs.contains_key("tech_001"));
        assert!(db.enemies.contains_key("enemy_000"));
        assert!(db.shops.contains_key("shop_00"));
        assert!(db.dialogue.contains_key("dlg.f80000.000"));
        assert!(db.palettes.contains_key("loc_000"));
        assert!(db.palettes.contains_key("spr_000"));

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn reexport_prunes_stale_dialogue_and_palette_files() {
        let rom = build_synthetic_export_rom();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let out_dir = std::env::temp_dir().join(format!("pendulum-prune-{nanos}"));
        let stale_dialogue = out_dir.join("data/dialogue/stale.json");
        let stale_palette = out_dir.join("assets/palettes/loc_999.json");

        fs::create_dir_all(stale_dialogue.parent().expect("dialogue parent")).unwrap();
        fs::create_dir_all(stale_palette.parent().expect("palettes parent")).unwrap();
        fs::write(
            &stale_dialogue,
            r#"{"dlg.stale.000":{"lines":["Stale line"]}}"#,
        )
        .unwrap();
        fs::write(
            &stale_palette,
            r#"{"id":"loc_999","colors":[{"r":0,"g":0,"b":0,"a":255}]}"#,
        )
        .unwrap();

        // Rejected unverified exports must leave pre-existing files untouched.
        assert!(matches!(
            export_base_pack(&rom, &out_dir, ExportOptions::default()),
            Err(ImportError::Rom(RomError::UnsupportedRomProfile { .. }))
        ));
        assert!(stale_dialogue.is_file());
        assert!(stale_palette.is_file());

        // Re-exporting prunes stale dialogue/palette files before writing fresh outputs.
        export_base_pack(
            &rom,
            &out_dir,
            ExportOptions {
                allow_unverified: true,
            },
        )
        .expect("re-export synthetic pack");
        assert!(!stale_dialogue.exists());
        assert!(!stale_palette.exists());

        let sandbox_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&sandbox_dir, &out_dir]).expect("mount re-exported pack");
        let db = stack.load_database().expect("load re-exported database");
        assert!(!db.dialogue.contains_key("dlg.stale.000"));
        assert!(!db.palettes.contains_key("loc_999"));
        assert!(db.dialogue.contains_key("dlg.f80000.000"));
        assert!(db.palettes.contains_key("loc_000"));

        let _ = fs::remove_dir_all(&out_dir);
    }
}
