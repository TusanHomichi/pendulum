use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use kit_pack::content::ASSETS_DIR;
use kit_pack::manifest::{LEGACY_MANIFEST_FILES, MANIFEST_FILE};
use pendulum_schema::PendulumExt;
use serde::Serialize;
use thiserror::Error;

use crate::audio::extract_audio;
use crate::base_pack_manifest;
use crate::campaign::{extract_campaign_tables, extract_overworld_and_eras_with_dict};
use crate::enemy_ai::extract_enemy_ai;
use crate::events::{EventContextTables, extract_location_events_with_context};
use crate::graphics::{
    GraphicsError, extract_location_palettes, extract_sprite_palettes, write_indexed_png,
};
use crate::lzss::LzssError;
use crate::maps::extract_maps;
use crate::rom::{RomError, RomImage};
use crate::sprites::extract_sprites_with_packets;
use crate::tables::{
    extract_characters, extract_enemies, extract_items, extract_shops, extract_techs,
};
use crate::text::{SubstringDictionary, extract_dialogue_tables};
use crate::tile_copy::attach_tile_copy_patches;
use crate::tilesets::{extract_font_8x8, extract_tile_assemblies, extract_tilesets};
use crate::ui_assets::{extract_font_vwf, extract_portraits};

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("could not decode the new-game {0}")]
    Opening(&'static str),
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

/// Record and asset counts emitted by [`export_base_pack`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportSummary {
    pub characters: usize,
    pub enemies: usize,
    pub enemy_ai: usize,
    pub techs: usize,
    pub items: usize,
    pub shops: usize,
    pub eras: usize,
    pub minigames: usize,
    pub endings: usize,
    pub flags: usize,
    pub dialogue_tables: usize,
    pub dialogue_entries: usize,
    pub location_palettes: usize,
    pub overworld_palettes: usize,
    pub sprite_palettes: usize,
    pub tilesets: usize,
    pub fonts: usize,
    pub portraits: usize,
    pub sprites: usize,
    pub sprite_anims: usize,
    pub maps: usize,
    pub tile_copy_maps: usize,
    pub exits: usize,
    pub actor_spawns: usize,
    pub scripts: usize,
    pub music_tracks: usize,
    pub sfx_banks: usize,
}

impl ExportSummary {
    /// Formats a human-readable export summary for CLI output.
    pub fn format_report(&self, out_dir: &Path) -> String {
        format!(
            "Exported base pack to {}\n  characters:         {}\n  enemies:            {}\n  enemy AI scripts:   {}\n  techs:              {}\n  items:              {}\n  shops:              {}\n  eras:               {}\n  minigames:          {}\n  endings:            {}\n  flags:              {}\n  dialogue:           {} tables ({} entries)\n  location palettes:  {}\n  overworld palettes: {}\n  sprite palettes:    {}\n  tilesets:           {}\n  fonts:              {}\n  portraits:          {}\n  sprites:            {}\n  sprite anims:       {}\n  maps:               {}\n  tile-copy maps:     {}\n  exits:              {}\n  actor spawns:       {}\n  scripts:            {}\n  music tracks:       {}\n  sfx banks:          {}",
            out_dir.display(),
            self.characters,
            self.enemies,
            self.enemy_ai,
            self.techs,
            self.items,
            self.shops,
            self.eras,
            self.minigames,
            self.endings,
            self.flags,
            self.dialogue_tables,
            self.dialogue_entries,
            self.location_palettes,
            self.overworld_palettes,
            self.sprite_palettes,
            self.tilesets,
            self.fonts,
            self.portraits,
            self.sprites,
            self.sprite_anims,
            self.maps,
            self.tile_copy_maps,
            self.exits,
            self.actor_spawns,
            self.scripts,
            self.music_tracks,
            self.sfx_banks,
        )
    }
}

/// Extracts palettes, tilesets, fonts, sprites, maps, RPG tables, and dialogue into `out_dir`.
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
    let mut enemies = extract_enemies(rom)?;
    let enemy_ai = extract_enemy_ai(rom, &mut enemies)?;
    let techs = extract_techs(rom, &dict)?;
    let items = extract_items(rom, &dict)?;
    let shops = extract_shops(rom)?;
    let dialogue_tables = extract_dialogue_tables(rom, &dict)?;
    let location_palettes = extract_location_palettes(rom)?;
    let sprite_palettes = extract_sprite_palettes(rom)?;
    let (l12_assemblies, l3_assemblies) = extract_tile_assemblies(rom)?;
    let tilesets = extract_tilesets(rom, &location_palettes)?;
    let font_8x8 = extract_font_8x8(rom)?;
    let font_vwf = extract_font_vwf(rom)?;
    let portraits = extract_portraits(rom)?;
    let enemy_indices: Vec<usize> = enemies
        .keys()
        .filter_map(|id| id.strip_prefix("enemy_")?.parse::<usize>().ok())
        .collect();
    let route = crate::opening::route(rom)?;
    let mut maps = extract_maps(rom, &l12_assemblies, &l3_assemblies)?;
    let overworld = extract_overworld_and_eras_with_dict(rom, &mut maps, &dict)?;
    maps.extend(overworld.maps);

    let valid_items: BTreeSet<String> = items.keys().cloned().collect();
    let valid_shops: BTreeSet<String> = shops.keys().cloned().collect();
    let valid_enemies: BTreeSet<String> = enemies.keys().cloned().collect();
    let valid_characters: BTreeSet<String> = characters.keys().cloned().collect();
    let event_ctx = EventContextTables {
        valid_items: Some(&valid_items),
        valid_shops: Some(&valid_shops),
        valid_enemies: Some(&valid_enemies),
        valid_characters: Some(&valid_characters),
    };
    let mut events =
        extract_location_events_with_context(rom, &mut maps, &dialogue_tables, &event_ctx)?;
    let tile_copy_maps = attach_tile_copy_patches(
        rom,
        &l12_assemblies,
        &l3_assemblies,
        &events.tile_copy_reqs,
        &mut maps,
    )?;
    let entry = if let Some(route) = route {
        crate::opening::extract(rom, route, &mut maps, &mut events, &dialogue_tables)?
    } else {
        // Unverified and synthetic images have no known new-game event layout.
        let entry_map = maps
            .iter()
            .find(|m| m.id == "loc_001")
            .or_else(|| maps.first())
            .map(|m| m.id.clone());
        PendulumExt {
            entry_spawn: entry_map.as_ref().map(|_| "default".to_string()),
            entry_map,
        }
    };
    let campaign = extract_campaign_tables(
        rom,
        &maps,
        &valid_items,
        &valid_characters,
        &overworld.eras,
        &events.referenced_flags,
    )?;
    let sprites = extract_sprites_with_packets(
        rom,
        &sprite_palettes,
        enemy_indices,
        events.npc_indices.iter().copied(),
    )?;
    let audio = extract_audio(rom)?;

    let data_dir = out_dir.join("data");
    let dialogue_dir = data_dir.join("dialogue");
    // A root pack holds its assets at their pack paths; `assets/` is the
    // overlay replacement folder and is refused in a root.
    let palettes_dir = out_dir.join("palettes");
    let tilesets_dir = out_dir.join("tilesets");
    let fonts_dir = out_dir.join("fonts");
    let portraits_dir = out_dir.join("portraits");
    let sprites_dir = out_dir.join("sprites");
    let audio_music_dir = out_dir.join("audio/music");
    let audio_sfx_dir = out_dir.join("audio/sfx");
    let maps_dir = out_dir.join("maps");
    let scripts_dir = out_dir.join("scripts");

    let manifest_path = out_dir.join(MANIFEST_FILE);
    let manifest_tmp = out_dir.join(format!("{MANIFEST_FILE}.tmp"));

    remove_if_exists(&manifest_path)?;
    remove_if_exists(&manifest_tmp)?;
    // Re-exporting into a folder written before the mod.json layout removes
    // the importer's legacy subfolders under `assets/` without wiping
    // unrelated files in `assets/`.
    for legacy in LEGACY_MANIFEST_FILES {
        remove_if_exists(&out_dir.join(legacy))?;
    }
    let legacy_assets_dir = out_dir.join(ASSETS_DIR);
    for sub in [
        "palettes",
        "tilesets",
        "fonts",
        "sprites",
        "audio/music",
        "audio/sfx",
    ] {
        remove_dir_if_exists(&legacy_assets_dir.join(sub))?;
    }
    remove_dir_if_empty(&legacy_assets_dir.join("audio"))?;
    remove_dir_if_empty(&legacy_assets_dir)?;
    reset_dir(&data_dir)?;
    create_dir(&dialogue_dir)?;
    reset_dir(&palettes_dir)?;
    reset_dir(&tilesets_dir)?;
    reset_dir(&fonts_dir)?;
    reset_dir(&portraits_dir)?;
    reset_dir(&sprites_dir)?;
    reset_dir(&audio_music_dir)?;
    reset_dir(&audio_sfx_dir)?;
    reset_dir(&maps_dir)?;
    reset_dir(&scripts_dir)?;

    write_json(&data_dir.join("characters.json"), &characters)?;
    write_json(&data_dir.join("enemies.json"), &enemies)?;
    write_json(&data_dir.join("enemy_ai.json"), &enemy_ai)?;
    write_json(&data_dir.join("techs.json"), &techs)?;
    write_json(&data_dir.join("items.json"), &items)?;
    write_json(&data_dir.join("shops.json"), &shops)?;
    write_json(&data_dir.join("eras.json"), &overworld.eras)?;
    write_json(&data_dir.join("minigames.json"), &campaign.minigames)?;
    write_json(&data_dir.join("endings.json"), &campaign.endings)?;
    write_json(&data_dir.join("flags.json"), &campaign.flags)?;

    let mut dialogue_entries = 0usize;
    for (stem, table) in &dialogue_tables {
        dialogue_entries += table.len();
        write_json(&dialogue_dir.join(format!("{stem}.json")), table)?;
    }

    for palette in location_palettes
        .iter()
        .chain(sprite_palettes.iter())
        .chain(overworld.palettes.iter())
    {
        write_json(&palettes_dir.join(format!("{}.json", palette.id)), palette)?;
    }

    for sheet in tilesets.iter().chain(overworld.tilesets.iter()) {
        write_indexed_png(
            &tilesets_dir.join(format!("{}.png", sheet.id)),
            sheet.width,
            sheet.height,
            &sheet.pixels,
            &sheet.palette,
        )?;
    }

    write_indexed_png(
        &fonts_dir.join(format!("{}.png", font_8x8.id)),
        font_8x8.width,
        font_8x8.height,
        &font_8x8.pixels,
        &font_8x8.palette,
    )?;
    write_indexed_png(
        &fonts_dir.join(format!("{}.png", font_vwf.sheet.id)),
        font_vwf.sheet.width,
        font_vwf.sheet.height,
        &font_vwf.sheet.pixels,
        &font_vwf.sheet.palette,
    )?;
    write_json(&fonts_dir.join("font_vwf.json"), &font_vwf.metadata)?;
    let mut font_count = 2usize;
    if let Some(ttf) = &font_vwf.ttf_bytes {
        write_bytes(&fonts_dir.join("pixel.ttf"), ttf)?;
        font_count += 1;
    }

    for portrait in &portraits {
        write_indexed_png(
            &portraits_dir.join(format!("{}.png", portrait.id)),
            portrait.width,
            portrait.height,
            &portrait.pixels,
            &portrait.palette,
        )?;
    }

    for sheet in &sprites.sheets {
        write_indexed_png(
            &sprites_dir.join(format!("{}.png", sheet.id)),
            sheet.width,
            sheet.height,
            &sheet.pixels,
            &sheet.palette,
        )?;
    }

    for anim in &sprites.anims {
        write_json(&sprites_dir.join(format!("{}.anim.json", anim.id)), anim)?;
    }

    for track in &audio.music_tracks {
        write_bytes(
            &audio_music_dir.join(format!("{}.spc", track.id)),
            &track.bytes,
        )?;
    }

    let sfx_banks = if let Some(sfx) = &audio.sfx {
        if !sfx.driver_spc.is_empty() {
            write_bytes(&audio_sfx_dir.join("sfx_driver.spc"), &sfx.driver_spc)?;
        }
        if !sfx.bank_0.is_empty() {
            write_bytes(&audio_sfx_dir.join("sfx_bank_0.bin"), &sfx.bank_0)?;
        }
        if !sfx.bank_1.is_empty() {
            write_bytes(&audio_sfx_dir.join("sfx_bank_1.bin"), &sfx.bank_1)?;
        }
        if !sfx.samples_brr.is_empty() {
            write_bytes(&audio_sfx_dir.join("sfx_samples.brr"), &sfx.samples_brr)?;
        }
        write_json(&audio_sfx_dir.join("sfx_banks.json"), &sfx.manifest)?;
        sfx.manifest.banks.len()
    } else {
        0
    };

    let mut exits = 0usize;
    for map in &maps {
        exits += map.exits.len();
        write_json(&maps_dir.join(format!("{}.json", map.id)), map)?;
    }

    for script in &events.scripts {
        write_bytes(
            &scripts_dir.join(format!("{}.script", script.id)),
            script.source.as_bytes(),
        )?;
    }

    let manifest = base_pack_manifest(rom.info()).with_game(entry);

    let manifest_val = manifest
        .to_value_compact_game()
        .map_err(|source| ImportError::Json {
            path: manifest_tmp.clone(),
            source,
        })?;
    write_json(&manifest_tmp, &manifest_val)?;
    fs::rename(&manifest_tmp, &manifest_path).map_err(|source| ImportError::Io {
        path: manifest_path,
        source,
    })?;

    Ok(ExportSummary {
        characters: characters.len(),
        enemies: enemies.len(),
        enemy_ai: enemy_ai.len(),
        techs: techs.len(),
        items: items.len(),
        shops: shops.len(),
        eras: overworld.eras.len(),
        minigames: campaign.minigames.len(),
        endings: campaign.endings.len(),
        flags: campaign.flags.len(),
        dialogue_tables: dialogue_tables.len(),
        dialogue_entries,
        location_palettes: location_palettes.len(),
        overworld_palettes: overworld.palettes.len(),
        sprite_palettes: sprite_palettes.len(),
        tilesets: tilesets.len() + overworld.tilesets.len(),
        fonts: font_count,
        portraits: portraits.len(),
        sprites: sprites.sheets.len(),
        sprite_anims: sprites.anims.len(),
        maps: maps.len(),
        tile_copy_maps,
        exits,
        actor_spawns: events.actor_spawns,
        scripts: events.scripts.len(),
        music_tracks: audio.music_tracks.len(),
        sfx_banks,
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

fn remove_dir_if_exists(path: &Path) -> Result<(), ImportError> {
    if path.exists() {
        fs::remove_dir_all(path).map_err(|source| ImportError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

/// Removes `path` if it is an empty directory. No directory there (missing,
/// or a path through a file) or one still holding files is left as it is;
/// any other failure (permissions, I/O) is an error.
fn remove_dir_if_empty(path: &Path) -> Result<(), ImportError> {
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::NotADirectory
                    | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(source) => Err(ImportError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn remove_if_exists(path: &Path) -> Result<(), ImportError> {
    if path.exists() {
        fs::remove_file(path).map_err(|source| ImportError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), ImportError> {
    let mut text = serde_json::to_string_pretty(value).map_err(|source| ImportError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    text.push('\n');
    write_bytes(path, text.as_bytes())
}

fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), ImportError> {
    fs::write(path, bytes).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::{SystemTime, UNIX_EPOCH};

    use pendulum_core::sim::types::SUBPIXELS_PER_PIXEL;
    use pendulum_core::{
        BattleMode, BattleState, ContentStack, Direction, InputFrame, WorldSim, validate_packs,
    };
    use pendulum_schema::{Element, ElementAffinity, MapKind, MinigameKind, TechLearnEntry};

    use super::*;
    use crate::audio::{
        AUDIO_BANK_BASE, AUDIO_IPL_DST_TABLE_OFFSET, AUDIO_IPL_SRC_TABLE_OFFSET, SFX_BANK_0_OFFSET,
        SFX_BANK_1_OFFSET, SONG_PTRS_OFFSET,
    };
    use crate::campaign::{
        ENDINGS_TABLE_OFFSET, MINIGAME_TABLE_OFFSET, tests::write_synthetic_bank06_overworld,
    };
    use crate::enemy_ai::{ENEMY_AI_PTRS_OFFSET, tests::write_synthetic_enemy_tech};
    use crate::maps::{
        EXITS_TABLE_END_SENTINEL, LOCATION_COUNT, LOCATION_EXITS_OFFSET, LOCATION_TABLE_OFFSET,
        MAP_PTRS_OFFSET, OVERWORLD_LOC_BASE,
    };
    use crate::rom::HIROM_4MB_SIZE;
    use crate::sprites::{
        ENEMY_GFX_PACKETS_OFFSET, NPC_GFX_PACKETS_OFFSET, SPRITE_ANIM_DURS_PTRS_OFFSET,
        SPRITE_ANIM_FRAMES_PTRS_OFFSET, SPRITE_ASM_PTRS_OFFSET, SPRITE_GFX_PTRS_OFFSET,
    };
    use crate::tables::TECH_TP_OFFSET;
    use crate::test_lzss::wrap_lzss_literals;
    use crate::tilesets::{
        FONT_8X8_OFFSET, L12_TILESET_COUNT, L12_TILESET_TABLE_OFFSET, TILE_ASSEMBLY_PTRS_OFFSET,
        TILESET_GFX_PTRS_OFFSET,
    };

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
        let mut init_sram = vec![0u8; 0x008A + 8 * 6];
        let hero = encode_ascii("Hero");
        init_sram[0x008A..0x008A + hero.len()].copy_from_slice(&hero);
        let lz_sram = wrap_lzss_literals(&init_sram);
        bytes[0x1B_0000..0x1B_0000 + lz_sram.len()].copy_from_slice(&lz_sram);

        let item1 = 0x0C_0B5E + 11;
        bytes[item1] = 0x20;
        let sword = encode_ascii("Sword");
        bytes[item1 + 1..item1 + 1 + sword.len()].copy_from_slice(&sword);

        let enemy0 = 0x0C_6500;
        let slime = encode_ascii("Slime");
        bytes[enemy0..enemy0 + slime.len()].copy_from_slice(&slime);
        bytes[0x0C_4700..0x0C_4702].copy_from_slice(&40u16.to_le_bytes());
        bytes[0x0C_4700 + 16..0x0C_4700 + 20].copy_from_slice(&[0x04, 0x04, 0x04, 0x04]);

        bytes[0x0C_2C6D..0x0C_2C6F].copy_from_slice(&0x2C9Du16.to_le_bytes());
        bytes[0x0C_2C9D..0x0C_2C9F].copy_from_slice(&[0x01, 0x00]);

        // Tileset table: mark unused L1/L2 slots 0xFF; tileset 0 uses chunk 20 in slot 0.
        bytes[L12_TILESET_TABLE_OFFSET..L12_TILESET_TABLE_OFFSET + L12_TILESET_COUNT * 8]
            .fill(0xFF);
        bytes[L12_TILESET_TABLE_OFFSET] = 20;

        let mut tile_l1 = [0u8; 32];
        tile_l1[0] = 0x80;
        let lz_l1 = wrap_lzss_literals(&tile_l1);
        bytes[0x28_0000..0x28_0000 + lz_l1.len()].copy_from_slice(&lz_l1);
        bytes[TILESET_GFX_PTRS_OFFSET + 20 * 3..TILESET_GFX_PTRS_OFFSET + 20 * 3 + 3]
            .copy_from_slice(&[0x00, 0x00, 0xE8]);

        // L3 tileset 0 chunk at 0x282000.
        let mut tile_l3 = [0u8; 16];
        tile_l3[0] = 0x80;
        let lz_l3 = wrap_lzss_literals(&tile_l3);
        bytes[0x28_2000..0x28_2000 + lz_l3.len()].copy_from_slice(&lz_l3);
        bytes[TILESET_GFX_PTRS_OFFSET..TILESET_GFX_PTRS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x20, 0xE8]);

        // Tile assembly 0 at 0x283000.
        let mut asm0 = [0u8; 8];
        asm0[0..2].copy_from_slice(&1u16.to_le_bytes());
        let lz_asm = wrap_lzss_literals(&asm0);
        bytes[0x28_3000..0x28_3000 + lz_asm.len()].copy_from_slice(&lz_asm);
        bytes[TILE_ASSEMBLY_PTRS_OFFSET..TILE_ASSEMBLY_PTRS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x30, 0xE8]);

        // Font 8x8 pixel.
        bytes[FONT_8X8_OFFSET] = 0x80;

        // Sprite 0 (pc_0) + assembly + animation.
        bytes[SPRITE_GFX_PTRS_OFFSET..SPRITE_GFX_PTRS_OFFSET + 3]
            .copy_from_slice(&[0xC0, 0x72, 0xD2]);
        bytes[0x12_72C0] = 0xAA;
        bytes[SPRITE_ASM_PTRS_OFFSET..SPRITE_ASM_PTRS_OFFSET + 3]
            .copy_from_slice(&[0xB0, 0x27, 0xDC]);
        bytes[0x1C_27B0] = 0x01;
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 2]
            .copy_from_slice(&0x3000u16.to_le_bytes());
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET + 2..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 4]
            .copy_from_slice(&0x3010u16.to_le_bytes());
        bytes[SPRITE_ANIM_DURS_PTRS_OFFSET..SPRITE_ANIM_DURS_PTRS_OFFSET + 2]
            .copy_from_slice(&0xA800u16.to_le_bytes());
        bytes[0x24_3000..0x24_3002].copy_from_slice(&[0x00, 0xFF]);
        bytes[0x24_A800] = 6;

        // Enemy sheet slot 79 (spr_079) + assembly 34 + anim 26 + enemy_000 packet -> spr_016 pal.
        let mut enemy_tile = [0u8; 32];
        enemy_tile[0] = 0x55;
        let lz_enemy = wrap_lzss_literals(&enemy_tile);
        bytes[0x29_0000..0x29_0000 + lz_enemy.len()].copy_from_slice(&lz_enemy);
        bytes[SPRITE_GFX_PTRS_OFFSET + 79 * 3..SPRITE_GFX_PTRS_OFFSET + 79 * 3 + 3]
            .copy_from_slice(&[0x00, 0x00, 0xE9]);
        bytes[SPRITE_ASM_PTRS_OFFSET + 34 * 3..SPRITE_ASM_PTRS_OFFSET + 34 * 3 + 3]
            .copy_from_slice(&[0x00, 0x30, 0xDC]);
        bytes[0x1C_3000] = 0x01;
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET + 26 * 2..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 26 * 2 + 2]
            .copy_from_slice(&0x3100u16.to_le_bytes());
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET + 27 * 2..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 27 * 2 + 2]
            .copy_from_slice(&0x3110u16.to_le_bytes());
        bytes[SPRITE_ANIM_DURS_PTRS_OFFSET + 26 * 2..SPRITE_ANIM_DURS_PTRS_OFFSET + 26 * 2 + 2]
            .copy_from_slice(&0xA820u16.to_le_bytes());
        bytes[0x24_3100..0x24_3102].copy_from_slice(&[0x00, 0xFF]);
        bytes[0x24_A820] = 8;
        bytes[ENEMY_GFX_PACKETS_OFFSET..ENEMY_GFX_PACKETS_OFFSET + 4]
            .copy_from_slice(&[79, 34, 16, 26]);
        // NPC 0 packet also links to spr_079 / asm 34 / pal 16 / anim 26.
        bytes[NPC_GFX_PACKETS_OFFSET..NPC_GFX_PACKETS_OFFSET + 5]
            .copy_from_slice(&[79, 34, 16, 26, 0]);

        // Raw map 1 (16x16 L1/L2) at 0x2A0000, bound to location 0 (bounds 0..3 x 0..3).
        // Map 0 stays unpopulated so untouched location slots skip cleanly.
        let mut raw_map = vec![0u8; 6 + 256 * 2];
        raw_map.extend_from_slice(&[0x80, 0x00, 0x01, 0x00]);
        let lz_map = wrap_lzss_literals(&raw_map);
        bytes[0x2A_0000..0x2A_0000 + lz_map.len()].copy_from_slice(&lz_map);
        bytes[MAP_PTRS_OFFSET + 3..MAP_PTRS_OFFSET + 6].copy_from_slice(&[0x00, 0x00, 0xEA]);
        bytes[LOCATION_TABLE_OFFSET] = 0x1E;
        bytes[LOCATION_TABLE_OFFSET + 4..LOCATION_TABLE_OFFSET + 6]
            .copy_from_slice(&1u16.to_le_bytes());
        bytes[LOCATION_TABLE_OFFSET + 10..LOCATION_TABLE_OFFSET + 14]
            .copy_from_slice(&[0, 0, 3, 3]);

        // Synthetic LZSS event (location 0 -> event 0 -> ptr 0xF70000 -> file 0x370000)
        // with 2 objects: obj_00 binds dialogue table 0xF80000 + music 0x1E;
        // obj_01 spawns NPC 0 right above default spawn and says Hi! then Bye!.
        bytes[0x3C_F9F0..0x3C_F9F3].copy_from_slice(&[0x00, 0x00, 0xF7]);
        let code_base = 1 + 2 * 32;
        let mut ev_payload = vec![0u8; code_base];
        ev_payload[0] = 2;
        let o0_init = ev_payload.len();
        ev_payload.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0xEA, 0x1E, 0x00]);
        let o0_idle = ev_payload.len();
        ev_payload.push(0x00);
        // default spawn on all-walkable 8x8 map (center 2,2 metatile -> tile (4,4));
        // spawn NPC 0 at metatile (2, 1) -> tile (4, 2), two tiles north of player.
        let o1_init = ev_payload.len();
        ev_payload.extend_from_slice(&[0x82, 0x00, 0x8B, 2, 1, 0x00]);
        let o1_act = ev_payload.len();
        ev_payload.extend_from_slice(&[
            0x16, 0x40, 0x01, 0x86, 0x05, 0xBB, 0x01, 0x10, 0x06, 0xBB, 0x00, 0x65, 0x80, 0x40,
            0x00,
        ]);
        let mut set_slot = |obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * 32 + slot * 2;
            ev_payload[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };
        set_slot(0, 0, o0_init);
        for s in 1..16 {
            set_slot(0, s, o0_idle);
        }
        set_slot(1, 0, o1_init);
        set_slot(1, 1, o1_act);
        for s in 2..16 {
            set_slot(1, s, o1_init);
        }
        let lzss = wrap_lzss_literals(&ev_payload);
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

        // Audio: IPL driver block 0 ($0200), song 0x1E (matching loc_000 music), SFX banks 0/1, BRR block.
        bytes[AUDIO_IPL_SRC_TABLE_OFFSET..AUDIO_IPL_SRC_TABLE_OFFSET + 2]
            .copy_from_slice(&0x24C3u16.to_le_bytes());
        bytes[AUDIO_IPL_DST_TABLE_OFFSET..AUDIO_IPL_DST_TABLE_OFFSET + 2]
            .copy_from_slice(&0x0200u16.to_le_bytes());
        let drv_off = AUDIO_BANK_BASE + 0x24C3;
        bytes[drv_off..drv_off + 2].copy_from_slice(&4u16.to_le_bytes());
        bytes[drv_off + 2..drv_off + 6].copy_from_slice(&[0x2F, 0xFE, 0x00, 0x00]);
        bytes[AUDIO_IPL_SRC_TABLE_OFFSET + 4..AUDIO_IPL_SRC_TABLE_OFFSET + 6]
            .copy_from_slice(&0x40B4u16.to_le_bytes());
        bytes[AUDIO_IPL_DST_TABLE_OFFSET + 4..AUDIO_IPL_DST_TABLE_OFFSET + 6]
            .copy_from_slice(&0x4700u16.to_le_bytes());
        let sfx_brr_off = AUDIO_BANK_BASE + 0x40B4;
        bytes[sfx_brr_off..sfx_brr_off + 2].copy_from_slice(&9u16.to_le_bytes());
        bytes[sfx_brr_off + 2..sfx_brr_off + 11]
            .copy_from_slice(&[0xB0, 1, 2, 3, 4, 5, 6, 7, 0x01]);
        bytes[SFX_BANK_0_OFFSET..SFX_BANK_0_OFFSET + 2].copy_from_slice(&4u16.to_le_bytes());
        bytes[SFX_BANK_0_OFFSET + 2..SFX_BANK_0_OFFSET + 6].copy_from_slice(&[1, 2, 3, 4]);
        bytes[SFX_BANK_1_OFFSET..SFX_BANK_1_OFFSET + 2].copy_from_slice(&4u16.to_le_bytes());
        bytes[SFX_BANK_1_OFFSET + 2..SFX_BANK_1_OFFSET + 6].copy_from_slice(&[5, 6, 7, 8]);

        let song_id = 0x1Eusize;
        bytes[SONG_PTRS_OFFSET + song_id * 3..SONG_PTRS_OFFSET + song_id * 3 + 3]
            .copy_from_slice(&[0x00, 0x00, 0xCB]);
        bytes[0x0B_0000..0x0B_0002].copy_from_slice(&4u16.to_le_bytes());
        bytes[0x0B_0002..0x0B_0006].copy_from_slice(&[1, 2, 3, 4]);

        RomImage::from_bytes(bytes).expect("synthetic export rom")
    }

    #[test]
    fn unverified_rom_is_rejected_by_default_and_boots_standalone_through_vfs() {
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
        assert_eq!(summary.enemy_ai, 0);
        assert_eq!(summary.shops, 1);
        assert_eq!(summary.eras, 0);
        assert_eq!(summary.minigames, 0);
        assert_eq!(summary.endings, 0);
        assert_eq!(summary.flags, 1);
        assert_eq!(summary.dialogue_tables, 1);
        assert_eq!(summary.dialogue_entries, 2);
        assert_eq!(summary.location_palettes, 88);
        assert_eq!(summary.overworld_palettes, 0);
        assert_eq!(summary.sprite_palettes, 256);
        assert_eq!(summary.tilesets, 2);
        assert_eq!(summary.fonts, 2);
        assert_eq!(summary.portraits, 7);
        assert_eq!(summary.sprites, 2);
        assert_eq!(summary.sprite_anims, 3);
        assert_eq!(summary.maps, 1);
        assert_eq!(summary.actor_spawns, 1);
        assert_eq!(summary.scripts, 1);
        assert_eq!(summary.music_tracks, 1);
        assert_eq!(summary.sfx_banks, 2);

        assert!(out_dir.join("tilesets/ts_l12_000.png").is_file());
        assert!(out_dir.join("tilesets/ts_l3_00.png").is_file());
        assert!(out_dir.join("fonts/font_8x8.png").is_file());
        assert!(out_dir.join("fonts/font_vwf.png").is_file());
        assert!(out_dir.join("fonts/font_vwf.json").is_file());
        assert!(out_dir.join("portraits/pc_0.png").is_file());
        assert!(out_dir.join("portraits/pc_6.png").is_file());
        assert!(out_dir.join("sprites/pc_0.png").is_file());
        assert!(out_dir.join("sprites/spr_079.png").is_file());
        assert!(out_dir.join("sprites/enemy_000.anim.json").is_file());
        assert!(out_dir.join("sprites/npc_000.anim.json").is_file());
        assert!(out_dir.join("scripts/loc_000.script").is_file());
        assert!(out_dir.join("audio/music/track_1e.spc").is_file());
        assert!(out_dir.join("audio/sfx/sfx_driver.spc").is_file());
        assert!(out_dir.join("audio/sfx/sfx_bank_0.bin").is_file());
        assert!(out_dir.join("audio/sfx/sfx_bank_1.bin").is_file());
        assert!(out_dir.join("audio/sfx/sfx_samples.brr").is_file());
        assert!(out_dir.join("audio/sfx/sfx_banks.json").is_file());
        assert!(out_dir.join("mod.json").is_file());
        assert!(!out_dir.join("mod.json.tmp").exists());

        let validation = validate_packs([&out_dir]);
        assert_eq!(validation.error_count(), 0, "{:?}", validation.diagnostics);
        assert_eq!(
            validation.warning_count(),
            0,
            "{:?}",
            validation.diagnostics
        );

        // Standalone mount without sandbox pack.
        let stack = ContentStack::mount([&out_dir]).expect("mount standalone exported pack");
        assert!(stack.resolve_file("audio/music/track_1e.spc").is_some());
        let db = stack.load_database().expect("load exported database");

        assert!(db.characters.contains_key("pc_0"));
        assert!(db.items.contains_key("item_001"));
        assert!(db.techs.contains_key("tech_001"));
        assert!(db.enemies.contains_key("enemy_000"));
        assert!(db.shops.contains_key("shop_00"));
        assert!(db.dialogue.contains_key("dlg.f80000.000"));
        assert!(db.palettes.contains_key("loc_000"));
        assert!(db.palettes.contains_key("spr_000"));
        assert!(db.sprite_anims.contains_key("pc_0"));
        assert!(db.sprite_anims.contains_key("npc_000"));
        assert!(db.scripts.contains_key("loc_000"));
        assert!(db.maps.contains_key("loc_000"));

        let enemy = &db.enemies["enemy_000"];
        let enemy_anim = db
            .sprite_anims
            .get(&enemy.sprite)
            .expect("enemy_000 sprite anim linked");
        assert_eq!(enemy_anim.sheet, "sprites/spr_079.png");
        assert!(stack.resolve_file(&enemy_anim.sheet).is_some());
        assert_eq!(enemy_anim.palette.as_deref(), Some("spr_016"));
        assert!(db.palettes.contains_key("spr_016"));
        assert!(enemy_anim.clips.contains_key("idle_down"));

        let mut sim = WorldSim::new(db).expect("boot standalone WorldSim");
        assert_eq!(sim.current_map().id, "loc_000");
        assert_eq!(sim.actors().len(), 1);
        assert_eq!(sim.actors()[0].sprite, "npc_000");

        // Walk up toward NPC 0 and activate it to verify decompiled script execution.
        for _ in 0..8 {
            sim.tick(InputFrame {
                move_x: 0,
                move_y: -1,
                ..InputFrame::default()
            });
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_dialogue().expect("first line").dialogue_id,
            "dlg.f80000.000"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.flag("rom_7f0140_b0"));
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_dialogue().expect("repeat line").dialogue_id,
            "dlg.f80000.001"
        );

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn reexport_prunes_all_stale_generated_files() {
        let rom = build_synthetic_export_rom();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let out_dir = std::env::temp_dir().join(format!("pendulum-prune-{nanos}"));
        let stale_files = [
            out_dir.join("data/dialogue/stale.json"),
            out_dir.join("data/stale_campaign.json"),
            out_dir.join("palettes/loc_999.json"),
            out_dir.join("tilesets/stale.png"),
            out_dir.join("sprites/stale.png"),
            out_dir.join("sprites/stale.anim.json"),
            out_dir.join("fonts/stale.png"),
            out_dir.join("audio/music/stale.spc"),
            out_dir.join("audio/sfx/stale.bin"),
            out_dir.join("maps/stale.json"),
            out_dir.join("scripts/stale.script"),
        ];

        for path in &stale_files {
            fs::create_dir_all(path.parent().expect("parent")).unwrap();
        }
        fs::write(
            &stale_files[0],
            r#"{"dlg.stale.000":{"lines":["Stale line"]}}"#,
        )
        .unwrap();
        fs::write(&stale_files[1], r#"{"stale":{}}"#).unwrap();
        fs::write(
            &stale_files[2],
            r#"{"id":"loc_999","colors":[{"r":0,"g":0,"b":0,"a":255}]}"#,
        )
        .unwrap();
        fs::write(&stale_files[3], b"stale").unwrap();
        fs::write(&stale_files[4], b"stale").unwrap();
        fs::write(
            &stale_files[5],
            r#"{"id":"stale","sheet":"sprites/stale.png","clips":{}}"#,
        )
        .unwrap();
        fs::write(&stale_files[6], b"stale").unwrap();
        fs::write(&stale_files[7], b"stale").unwrap();
        fs::write(&stale_files[8], b"stale").unwrap();
        fs::write(
            &stale_files[9],
            r#"{"id":"stale","name":"Stale","width":1,"height":1,"layers":[],"collision":[false]}"#,
        )
        .unwrap();
        fs::write(&stale_files[10], "handler init(\"stale\") {\n}\n").unwrap();
        // A folder exported before the mod.json layout.
        let legacy_files = [
            out_dir.join("pack.json"),
            out_dir.join("assets/palettes/loc_000.json"),
            out_dir.join("assets/audio/music/track_1e.spc"),
        ];
        for path in &legacy_files {
            fs::create_dir_all(path.parent().expect("parent")).unwrap();
            fs::write(path, b"{}").unwrap();
        }

        // Rejected unverified exports must leave pre-existing files untouched.
        assert!(matches!(
            export_base_pack(&rom, &out_dir, ExportOptions::default()),
            Err(ImportError::Rom(RomError::UnsupportedRomProfile { .. }))
        ));
        assert!(stale_files.iter().all(|p| p.is_file()));

        // Re-exporting prunes all stale generated files before writing fresh outputs.
        export_base_pack(
            &rom,
            &out_dir,
            ExportOptions {
                allow_unverified: true,
            },
        )
        .expect("re-export synthetic pack");
        assert!(stale_files.iter().all(|p| !p.exists()));
        assert!(legacy_files.iter().all(|p| !p.exists()));
        assert!(!out_dir.join("assets").exists());

        let stack = ContentStack::mount([&out_dir]).expect("mount re-exported pack");
        let db = stack.load_database().expect("load re-exported database");
        assert!(!db.dialogue.contains_key("dlg.stale.000"));
        assert!(!db.palettes.contains_key("loc_999"));
        assert!(!db.sprite_anims.contains_key("stale"));
        assert!(!db.maps.contains_key("stale"));
        assert!(db.dialogue.contains_key("dlg.f80000.000"));
        assert!(db.palettes.contains_key("loc_000"));

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn reexport_keeps_unrelated_files_under_assets() {
        let rom = build_synthetic_export_rom();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let out_dir = std::env::temp_dir().join(format!("pendulum-assets-keep-{nanos}"));
        let legacy = [
            out_dir.join("assets/palettes/loc_000.json"),
            out_dir.join("assets/audio/music/track_1e.spc"),
        ];
        let unrelated: [(PathBuf, &[u8]); 3] = [
            (out_dir.join("assets/notes.txt"), b"keep me"),
            (out_dir.join("assets/mine/art.png"), b"my art"),
            (out_dir.join("assets/audio/custom.ogg"), b"my sound"),
        ];
        for path in legacy.iter().chain(unrelated.iter().map(|(p, _)| p)) {
            fs::create_dir_all(path.parent().expect("parent")).unwrap();
            fs::write(path, b"{}").unwrap();
        }
        for (path, bytes) in &unrelated {
            fs::write(path, bytes).unwrap();
        }

        export_base_pack(
            &rom,
            &out_dir,
            ExportOptions {
                allow_unverified: true,
            },
        )
        .expect("re-export keeps the player's own files");
        assert!(legacy.iter().all(|p| !p.exists()));
        assert!(!out_dir.join("assets/palettes").exists());
        assert!(!out_dir.join("assets/audio/music").exists());
        for (path, bytes) in &unrelated {
            assert_eq!(&fs::read(path).unwrap(), bytes, "{}", path.display());
        }

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[cfg(unix)]
    #[test]
    fn remove_dir_if_empty_reports_only_unexpected_failures() {
        use std::os::unix::fs::PermissionsExt;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("pendulum-rmdir-{nanos}"));
        fs::create_dir_all(root.join("full")).unwrap();
        fs::write(root.join("full/keep.txt"), b"keep").unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("file"), b"not a directory").unwrap();

        // Nothing there, or a directory still holding files: left alone.
        remove_dir_if_empty(&root.join("missing")).expect("missing");
        remove_dir_if_empty(&root.join("file/child")).expect("through a file");
        remove_dir_if_empty(&root.join("full")).expect("not empty");
        assert_eq!(fs::read(root.join("full/keep.txt")).unwrap(), b"keep");
        remove_dir_if_empty(&root.join("empty")).expect("empty");
        assert!(!root.join("empty").exists());

        // A failure the cleanup does not expect is reported, not swallowed.
        let locked = root.join("locked");
        fs::create_dir_all(locked.join("empty")).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        // Permission bits bind only an unprivileged process.
        let enforced = fs::write(locked.join("probe"), b"").is_err();
        let result = remove_dir_if_empty(&locked.join("empty"));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if enforced {
            match result {
                Err(ImportError::Io { path, source }) => {
                    assert_eq!(path, locked.join("empty"));
                    assert_eq!(source.kind(), io::ErrorKind::PermissionDenied);
                }
                other => panic!("expected a permission error, got {other:?}"),
            }
            assert!(locked.join("empty").is_dir());
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn exports_campaign_tables_enemy_ai_and_overworld_and_boots_standalone() {
        let mut bytes = build_synthetic_export_rom().bytes().to_vec();

        // Learnable tech TP threshold for pc_0 slot 1 -> tech_002 = 15 TP.
        bytes[TECH_TP_OFFSET + 2..TECH_TP_OFFSET + 4].copy_from_slice(&15u16.to_le_bytes());

        // Enemy 000 elemental affinities + retail Bank $0C AI pointer & turn/counter bytecode.
        bytes[0x0C_4700 + 16..0x0C_4700 + 20].copy_from_slice(&[0x02, 0x00, 0x08, 0x84]);
        write_synthetic_enemy_tech(&mut bytes, 0x7F, 0x0C, 0x03, 0, 0, 5, 0x00);
        bytes[ENEMY_AI_PTRS_OFFSET..ENEMY_AI_PTRS_OFFSET + 2]
            .copy_from_slice(&0x9800u16.to_le_bytes());
        let ai_stream = [
            // Section 0 (Turn): HpBelowPct(50) -> Heal Self (tech 0x7F)
            0x01, 0x03, 0x00, 0x00, 0xFE, //
            0x02, 0x7F, 0x03, 0x00, 0x00, 0x00, 0xFE, //
            0xFF, //
            // Section 1 (Counter): OnPhysicalHit -> Attack 01 (115%)
            0x15, 0x04, 0x00, 0x00, 0xFE, //
            0x01, 0x01, 0x06, 0x00, 0xFE, //
            0xFF,
        ];
        bytes[0x0C_9800..0x0C_9800 + ai_stream.len()].copy_from_slice(&ai_stream);

        // Retail Bank $06 Mode 7 overworld ow_00 + bidirectional exit with loc_000.
        write_synthetic_bank06_overworld(&mut bytes);
        bytes[LOCATION_EXITS_OFFSET..LOCATION_EXITS_OFFSET + 2]
            .copy_from_slice(&EXITS_TABLE_END_SENTINEL.to_le_bytes());
        for loc in 1..=LOCATION_COUNT {
            bytes[LOCATION_EXITS_OFFSET + loc * 2..LOCATION_EXITS_OFFSET + loc * 2 + 2]
                .copy_from_slice(&(EXITS_TABLE_END_SENTINEL + 7).to_le_bytes());
        }
        let rec_off = LOCATION_EXITS_OFFSET + usize::from(EXITS_TABLE_END_SENTINEL);
        bytes[rec_off] = 2;
        bytes[rec_off + 1] = 1;
        bytes[rec_off + 2] = 0x00;
        bytes[rec_off + 3..rec_off + 5].copy_from_slice(&(OVERWORLD_LOC_BASE as u16).to_le_bytes());
        bytes[rec_off + 5] = 14;
        bytes[rec_off + 6] = 8;

        // Minigames: Mode7Race on ow_00 + TimedReflex.
        bytes[MINIGAME_TABLE_OFFSET..MINIGAME_TABLE_OFFSET + 5].copy_from_slice(b"PMNG\x02");
        bytes[MINIGAME_TABLE_OFFSET + 5..MINIGAME_TABLE_OFFSET + 21]
            .copy_from_slice(&[0, 0, 2, 2, 1, 100, 0, 40, 10, 48, 84, 0x20, 0x01, 1, 8, 3]);
        bytes[MINIGAME_TABLE_OFFSET + 21..MINIGAME_TABLE_OFFSET + 37]
            .copy_from_slice(&[1, 0, 0, 0, 0, 50, 0, 3, 24, 140, 50, 0x22, 0x01, 0, 0, 0]);

        // Endings: fallback + gated ending requiring rom_7f0130_b0.
        bytes[ENDINGS_TABLE_OFFSET..ENDINGS_TABLE_OFFSET + 5].copy_from_slice(b"PEND\x02");
        bytes[ENDINGS_TABLE_OFFSET + 5..ENDINGS_TABLE_OFFSET + 21].copy_from_slice(&[
            1,
            0,
            0,
            0b0000_0001,
            0,
            0,
            0,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            0,
            0,
        ]);
        bytes[ENDINGS_TABLE_OFFSET + 21..ENDINGS_TABLE_OFFSET + 37].copy_from_slice(&[
            2,
            10,
            0,
            0b0000_0001,
            0x30,
            0x01,
            0,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            0,
            0,
        ]);

        let rom = RomImage::from_bytes(bytes).expect("extended synthetic export rom");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let out_dir = std::env::temp_dir().join(format!("pendulum-import-campaign-{nanos}"));

        let summary = export_base_pack(
            &rom,
            &out_dir,
            ExportOptions {
                allow_unverified: true,
            },
        )
        .expect("export extended synthetic pack");

        assert_eq!(summary.enemy_ai, 1);
        assert_eq!(summary.eras, 1);
        assert_eq!(summary.minigames, 2);
        assert_eq!(summary.endings, 2);
        assert_eq!(summary.overworld_palettes, 1);
        assert_eq!(summary.maps, 2);
        assert!(summary.flags >= 4);

        let validation = validate_packs([&out_dir]);
        assert_eq!(validation.error_count(), 0, "{:?}", validation.diagnostics);
        assert_eq!(
            validation.warning_count(),
            0,
            "{:?}",
            validation.diagnostics
        );

        let db = ContentStack::mount([&out_dir])
            .expect("mount extended pack")
            .load_database()
            .expect("load extended database");

        assert_eq!(
            db.characters["pc_0"].learnable_techs,
            vec![TechLearnEntry {
                tech_id: "tech_002".to_string(),
                tp_required: 15,
            }]
        );
        let slime = &db.enemies["enemy_000"];
        assert_eq!(slime.ai_script.as_deref(), Some("ai_enemy_000"));
        assert_eq!(
            slime.elemental_affinities.get(&Element::Lightning).copied(),
            Some(ElementAffinity::Weak)
        );
        assert!(db.enemy_ai.contains_key("ai_enemy_000"));
        assert_eq!(db.enemy_ai["ai_enemy_000"].turn_rules.len(), 1);
        assert_eq!(db.enemy_ai["ai_enemy_000"].counter_rules.len(), 1);
        assert!(db.eras.contains_key("era_00"));
        assert!(matches!(
            db.minigames["minigame_00"].kind,
            MinigameKind::Mode7Race(_)
        ));
        assert!(matches!(
            db.minigames["minigame_01"].kind,
            MinigameKind::TimedReflex(_)
        ));
        assert_eq!(db.endings.len(), 2);
        assert!(db.flags.contains_key("rom_7f0130_b0"));
        assert_eq!(db.maps["ow_00"].kind, MapKind::Overworld);
        assert_eq!(db.maps["ow_00"].palette.as_deref(), Some("ow_00"));
        assert_eq!(db.maps["ow_00"].tileset.as_deref(), Some("ts_ow_00"));
        assert!(out_dir.join("tilesets/ts_ow_00.png").is_file());
        assert!(db.palettes.contains_key("ow_00"));
        assert!(db.maps["ow_00"].mode7.is_some());
        assert!(
            db.maps["loc_000"]
                .exits
                .iter()
                .any(|e| e.target_map == "ow_00")
        );
        assert!(
            db.maps["ow_00"]
                .exits
                .iter()
                .any(|e| e.target_map == "loc_000")
        );
        let ts_file = fs::File::open(out_dir.join("tilesets/ts_ow_00.png"))
            .expect("open exported ts_ow_00.png");
        let mut decoder = png::Decoder::new(std::io::BufReader::new(ts_file));
        decoder.set_transformations(png::Transformations::IDENTITY);
        let mut reader = decoder.read_info().expect("read ts_ow_00 png info");
        let mut buf = vec![0u8; reader.output_buffer_size().expect("png buf size")];
        let info = reader.next_frame(&mut buf).expect("decode ts_ow_00 png");
        let mut ow_tilesets = BTreeMap::new();
        ow_tilesets.insert(
            "ts_ow_00".to_string(),
            pendulum_core::TileSheet {
                width: info.width,
                height: info.height,
                data: pendulum_core::TileSheetData::Indexed {
                    indices: buf[..info.buffer_size()].to_vec(),
                    bpp: 4,
                    fallback_palette: Vec::new(),
                },
            },
        );
        let (_, _, ground_rgba) = pendulum_core::composite_mode7_ground_rgba(
            &db.maps["ow_00"],
            db.palettes.get("ow_00"),
            0,
            &ow_tilesets,
        );
        let (chunks, _) = ground_rgba.as_chunks::<4>();
        let distinct_colors: BTreeSet<[u8; 4]> = chunks.iter().copied().collect();
        assert!(distinct_colors.len() >= 3);

        let mut sim = WorldSim::new(db).expect("boot extended WorldSim");
        assert_eq!(
            sim.resolve_ending().map(|(id, _)| id).as_deref(),
            Some("ending_00")
        );
        let mut save = sim.to_save_data();
        save.flags.insert("rom_7f0130_b0".to_string(), true);
        sim.restore_save(&save).expect("restore ending flag");
        assert_eq!(
            sim.resolve_ending().map(|(id, _)| id).as_deref(),
            Some("ending_01")
        );

        sim.enter_map("ow_00", Some("default"))
            .expect("enter ow_00 overworld");
        assert_eq!(sim.current_map().kind, MapKind::Overworld);

        let battle = BattleState::start(
            "enc_00",
            &["enemy_000".to_string()],
            BattleMode::Wait,
            sim.party(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &[(48 * SUBPIXELS_PER_PIXEL, 48 * SUBPIXELS_PER_PIXEL)],
            Direction::Down,
            sim.current_map(),
            sim.db(),
        )
        .expect("start battle with exported enemy_000");
        assert_eq!(battle.enemies[0].ai_script.as_deref(), Some("ai_enemy_000"));

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn exports_tile_copy_map_load_off_map_scratch_p0_banks_and_runs_in_world_sim() {
        let mut bytes = build_synthetic_export_rom().bytes().to_vec();

        // L1/L2 tile assembly 0 (259 metatiles) at 0x2B0000 (SNES 0xEB0000):
        //   metatile 1   -> tile 2 (bank 0 L1), metatile 2   -> tile 3 (bank 0 L2)
        //   metatile 257 -> tile 6 (bank 1 L1), metatile 258 -> tile 8 (bank 1 L2)
        let mut l12_asm = vec![0u8; 259 * 8];
        for (idx, word) in [(1usize, 1u16), (2, 2), (257, 5), (258, 7)] {
            for q in 0..4 {
                let off = idx * 8 + q * 2;
                l12_asm[off..off + 2].copy_from_slice(&word.to_le_bytes());
            }
        }
        let lz_l12_asm = wrap_lzss_literals(&l12_asm);
        bytes[0x2B_0000..0x2B_0000 + lz_l12_asm.len()].copy_from_slice(&lz_l12_asm);
        bytes[TILE_ASSEMBLY_PTRS_OFFSET..TILE_ASSEMBLY_PTRS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xEB]);

        // L3 tile assembly 0 (index 64) at 0x2B2000 (SNES 0xEB2000): metatile 1 -> tile 4.
        let mut l3_asm = vec![0u8; 2 * 8];
        for q in 0..4 {
            let off = 8 + q * 2;
            l3_asm[off..off + 2].copy_from_slice(&3u16.to_le_bytes());
        }
        let lz_l3_asm = wrap_lzss_literals(&l3_asm);
        bytes[0x2B_2000..0x2B_2000 + lz_l3_asm.len()].copy_from_slice(&lz_l3_asm);
        bytes[TILE_ASSEMBLY_PTRS_OFFSET + 64 * 3..TILE_ASSEMBLY_PTRS_OFFSET + 64 * 3 + 3]
            .copy_from_slice(&[0x00, 0x20, 0xEB]);

        // Raw map 1: 32x32 L1/L2/L3 (has_l3 = true).
        let mut raw_map = vec![0u8; 6 + 1024 * 3];
        raw_map[0] = 0x55; // L1=32x32, L2=32x32
        raw_map[1] = 0x85; // has_l3=true, L3=32x32
        let l1_off = 6;
        let l2_off = l1_off + 1024;
        let l3_off = l2_off + 1024;
        // Visible cell (8, 8): L1=1 (bank 0 -> tile 2), L2=2 (bank 0 -> tile 3), L3=0, walkable.
        raw_map[l1_off + 8 * 32 + 8] = 1;
        raw_map[l2_off + 8 * 32 + 8] = 2;
        // Off-crop cell BEFORE crop origin at (2, 2): L1=1 + bank1 (tile 6), L2=2 + bank1 (tile 8), L3=1 (tile 4), solid.
        raw_map[l1_off + 2 * 32 + 2] = 1;
        raw_map[l2_off + 2 * 32 + 2] = 2;
        raw_map[l3_off + 2 * 32 + 2] = 1;
        // Properties: 66 walkable bank-0 cells (elevation 1), cell (2,2)=66 with p0=0x07 (L1+L2 bank bits + shape 1)
        // and p2=0x80 (elevation 0 -> solid), then remaining 957 walkable bank-0 cells (3*256 + 189).
        raw_map.extend_from_slice(&[0x80, 0x00, 0x01, 66]);
        raw_map.extend_from_slice(&[0x07, 0x00, 0x80]);
        raw_map.extend_from_slice(&[0x80, 0x00, 0x01, 0x00]);
        raw_map.extend_from_slice(&[0x80, 0x00, 0x01, 0x00]);
        raw_map.extend_from_slice(&[0x80, 0x00, 0x01, 0x00]);
        raw_map.extend_from_slice(&[0x80, 0x00, 0x01, 189]);
        let lz_map = wrap_lzss_literals(&raw_map);
        bytes[0x2A_0000..0x2A_0000 + lz_map.len()].copy_from_slice(&lz_map);
        bytes[MAP_PTRS_OFFSET + 3..MAP_PTRS_OFFSET + 6].copy_from_slice(&[0x00, 0x00, 0xEA]);

        // loc_000: map 1, cropped to (6, 6)..=(11, 11) -> 12x12 tiles, crop_origin=(6, 6), ev_id=0.
        let loc0 = LOCATION_TABLE_OFFSET;
        bytes[loc0] = 0x1E;
        bytes[loc0 + 4..loc0 + 6].copy_from_slice(&1u16.to_le_bytes());
        bytes[loc0 + 8..loc0 + 10].copy_from_slice(&0u16.to_le_bytes());
        bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[6, 6, 11, 11]);

        // loc_002: shares raw map 1 with NO copy_tiles (ev_id=1 unpopulated) -> must keep tile_copy=None.
        let loc2 = LOCATION_TABLE_OFFSET + 2 * 14;
        bytes[loc2] = 0x1E;
        bytes[loc2 + 4..loc2 + 6].copy_from_slice(&1u16.to_le_bytes());
        bytes[loc2 + 8..loc2 + 10].copy_from_slice(&1u16.to_le_bytes());
        bytes[loc2 + 10..loc2 + 14].copy_from_slice(&[6, 6, 11, 11]);

        // Event 0 on loc_000:
        //   obj_00 slot 0: B8 0xF80000, EA 0x1E, 00
        //   obj_00 slot 1 ($C0:595C):
        //     0xE4: save visible (8,8) -> off-map scratch (40,40) (outside 32x32 RawMap, valid in 64x64 WRAM)
        //     0xE4: patch off-crop (2,2) (with p0 L1/L2 banks + L3 + solid) -> visible (8,8)
        //   obj_01: NPC 0 at metatile (9, 8) -> local tile (6, 4), 2 tiles north of default spawn (6, 6);
        //     activate runs 0xE5: restore visible (8,8) from off-map scratch (40,40).
        let mut ev = vec![0u8; 1 + 2 * 32];
        ev[0] = 2;
        let o0_init = ev.len();
        ev.extend_from_slice(&[0xB8, 0x00, 0x00, 0xF8, 0xEA, 0x1E, 0x00]);
        let o0_slot1 = ev.len();
        ev.extend_from_slice(&[
            0xE4, 8, 8, 8, 8, 40, 40, 0x2F, // visible -> off-map scratch
            0xE4, 2, 2, 2, 2, 8, 8, 0x2F, // off-crop (p0 banks + L3 + solid) -> visible
            0x00,
        ]);
        let o0_idle = ev.len();
        ev.push(0x00);
        let o1_init = ev.len();
        ev.extend_from_slice(&[0x82, 0x00, 0x8B, 9, 8, 0x00]);
        let o1_act = ev.len();
        ev.extend_from_slice(&[
            0xE5, 40, 40, 40, 40, 8, 8, 0x2F, // restore from off-map scratch
            0x00,
        ]);
        let mut set_slot = |obj: usize, slot: usize, abs_idx: usize| {
            let rel = (abs_idx - 1) as u16;
            let off = 1 + obj * 32 + slot * 2;
            ev[off..off + 2].copy_from_slice(&rel.to_le_bytes());
        };
        set_slot(0, 0, o0_init);
        set_slot(0, 1, o0_slot1);
        for s in 2..16 {
            set_slot(0, s, o0_idle);
        }
        set_slot(1, 0, o1_init);
        set_slot(1, 1, o1_act);
        for s in 2..16 {
            set_slot(1, s, o1_init);
        }
        let lz_ev = wrap_lzss_literals(&ev);
        bytes[0x37_0000..0x37_0000 + lz_ev.len()].copy_from_slice(&lz_ev);
        bytes[0x3C_F9F0..0x3C_F9F3].copy_from_slice(&[0x00, 0x00, 0xF7]);

        let rom = RomImage::from_bytes(bytes).expect("tile-copy synthetic rom");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let out_dir = std::env::temp_dir().join(format!("pendulum-import-tile-copy-{nanos}"));

        let summary = export_base_pack(
            &rom,
            &out_dir,
            ExportOptions {
                allow_unverified: true,
            },
        )
        .expect("export tile-copy pack");
        assert_eq!(summary.maps, 2);
        assert_eq!(summary.tile_copy_maps, 1);

        let validation = validate_packs([&out_dir]);
        assert_eq!(validation.error_count(), 0, "{:?}", validation.diagnostics);
        assert_eq!(
            validation.warning_count(),
            0,
            "{:?}",
            validation.diagnostics
        );

        let db = ContentStack::mount([&out_dir])
            .expect("mount tile-copy pack")
            .load_database()
            .expect("load tile-copy db");
        assert!(db.maps["loc_002"].tile_copy.is_none());
        let cfg = db.maps["loc_000"]
            .tile_copy
            .as_ref()
            .expect("loc_000 tile_copy config");
        assert_eq!(cfg.cell_tiles, 2);
        assert_eq!((cfg.canvas_width, cfg.canvas_height), (64, 64));
        assert_eq!((cfg.crop_origin_x, cfg.crop_origin_y), (6, 6));
        assert_eq!(cfg.patches.len(), 1);
        assert_eq!(
            (
                cfg.patches[0].x,
                cfg.patches[0].y,
                cfg.patches[0].width,
                cfg.patches[0].height
            ),
            (2, 2, 1, 1)
        );

        let mut sim = WorldSim::new(db).expect("boot tile-copy sim");
        assert_eq!(sim.current_map().id, "loc_000");

        // Metatile (8, 8) maps to local tile (4, 4) on 12x12 map (index 4 * 12 + 4 = 52).
        let cell_idx = 4 * 12 + 4;
        let rev_after_init = sim.map_tile_revision();
        assert!(rev_after_init > 0);
        assert_eq!(sim.current_map().layers[0].tiles[cell_idx].tile, 6);
        assert_eq!(sim.current_map().layers[1].tiles[cell_idx].tile, 8);
        assert_eq!(sim.current_map().layers[2].tiles[cell_idx].tile, 4);
        assert!(sim.current_map().collision[cell_idx]);

        // Walk up toward obj_01 at (6, 4) and activate it -> 0xE5 restores from off-map scratch (40, 40)!
        for _ in 0..8 {
            sim.tick(InputFrame {
                move_y: -1,
                ..InputFrame::default()
            });
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.map_tile_revision() > rev_after_init);
        assert_eq!(sim.current_map().layers[0].tiles[cell_idx].tile, 2);
        assert_eq!(sim.current_map().layers[1].tiles[cell_idx].tile, 3);
        assert_eq!(sim.current_map().layers[2].tiles[cell_idx].tile, 0);
        assert!(!sim.current_map().collision[cell_idx]);

        // Save/restore preserves restored tile state and off-map scratch replay.
        let save = sim.to_save_data();
        sim.restore_save(&save).expect("restore tile-copy save");
        assert_eq!(sim.current_map().layers[0].tiles[cell_idx].tile, 2);
        assert_eq!(sim.current_map().layers[1].tiles[cell_idx].tile, 3);
        assert_eq!(sim.current_map().layers[2].tiles[cell_idx].tile, 0);
        assert!(!sim.current_map().collision[cell_idx]);

        let _ = fs::remove_dir_all(&out_dir);
    }
}
