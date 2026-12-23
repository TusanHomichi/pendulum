pub mod audio;
pub mod campaign;
mod campaign_retail;
pub mod enemy_ai;
pub mod events;
pub mod events_audit;
mod events_init;
mod events_mem;
mod events_ops;
pub mod export;
pub mod graphics;
pub mod lzss;
pub mod maps;
mod opening;
mod overworld_bank06;
pub mod rom;
pub mod sprites;
mod sprites_oam;
pub mod tables;
pub mod text;
pub mod tile_copy;
pub mod tilesets;
pub mod ui_assets;

#[cfg(test)]
#[path = "../tests/support/load_event.rs"]
mod test_load_event;
#[cfg(test)]
#[path = "../tests/support/lzss.rs"]
mod test_lzss;

pub use audio::{
    ExtractedAudio, ExtractedSfxData, ExtractedSpcTrack, SPC_FILE_SIZE, SfxBankRecord,
    SfxBanksManifest, SfxSampleEntry, extract_audio,
};
pub use campaign::{
    ENDINGS_TABLE_OFFSET, ExtractedCampaignTables, ExtractedOverworld, MINIGAME_TABLE_OFFSET,
    OVERWORLD_BG3_MAPS_OFFSET, OVERWORLD_COLLISION_OFFSET, OVERWORLD_ERA_HDRS_OFFSET,
    OVERWORLD_EXITS_OFFSET, OVERWORLD_GFX_PTRS_OFFSET, OVERWORLD_MAP_COUNT,
    OVERWORLD_METATILES_OFFSET, OVERWORLD_PALETTES_OFFSET, OVERWORLD_PTRS_OFFSET,
    OVERWORLD_SCRIPTS_OFFSET, decode_snes_64x32_screenblocks, extract_campaign_tables,
    extract_overworld_and_eras,
};
pub use enemy_ai::{
    ENEMY_AI_PTRS_OFFSET, ENEMY_TECH_CTRL_LOW_OFFSET, ENEMY_TECH_CTRL_OFFSET,
    ENEMY_TECH_EFFECT_OFFSET, ENEMY_TECH_TARGETING_OFFSET, extract_enemy_ai,
};
pub use events::{
    EventContextTables, ExtractedEvents, ExtractedScript, extract_location_events,
    extract_location_events_with_context,
};
pub use events_audit::{EventAuditSummary, audit_location_events, is_decoded_event_opcode};
pub use export::{ExportOptions, ExportSummary, ImportError, export_base_pack};
pub use graphics::{
    GraphicsError, LOCATION_PALETTE_ANIMS_DATA_OFFSET, LOCATION_PALETTE_ANIMS_OFFSET,
    LOCATION_PALETTE_COUNT, LOCATION_PALETTES_OFFSET, SPRITE_PALETTE_COUNT, SPRITE_PALETTES_OFFSET,
    assemble_tile_sheet, bgr555_to_rgba8, decode_palette_bgr555, decode_tile_2bpp,
    decode_tile_4bpp, encode_indexed_png, extract_location_palettes, extract_sprite_palettes,
    write_indexed_png,
};
pub use lzss::{LzssError, LzssOutput, decompress_lzss, decompress_lzss_with_stats};
pub use maps::{RawMap, decode_raw_map, extract_maps};
pub use rom::{
    HIROM_4MB_SIZE, RomError, RomImage, RomInfo, SMC_HEADER_SIZE, US_V1_CHECKSUM, US_V1_COMPLEMENT,
    US_V1_SHA256,
};
pub use sprites::{
    ENEMY_GFX_PACKET_COUNT, ENEMY_GFX_PACKET_STRIDE, ENEMY_GFX_PACKETS_OFFSET, ExtractedSprites,
    NPC_GFX_PACKET_COUNT, NPC_GFX_PACKET_STRIDE, NPC_GFX_PACKETS_OFFSET, extract_sprites,
    extract_sprites_with_packets,
};
pub use tables::{
    extract_characters, extract_enemies, extract_items, extract_shops, extract_techs,
};
pub use text::{
    EVENT_PTR_TABLE_OFFSET, SubstringDictionary, decode_compressed_inline, decode_compressed_lines,
    decode_fixed_name, decode_glyph, extract_dialogue_tables,
};
pub use tile_copy::{
    MapTileCopyReqs, Slot1HoistBlockReason, TileCopyImportAudit, TileCopyRect, TileCopySkipReason,
    attach_tile_copy_patches,
};
pub use tilesets::{
    IndexedImage, TileAssembly, extract_font_8x8, extract_tile_assemblies, extract_tilesets,
};
pub use ui_assets::{
    ExtractedVwfFont, FONT_VWF_LEFT_OFFSET, FONT_VWF_RIGHT_OFFSET, FONT_VWF_WIDTHS_OFFSET,
    PORTRAIT_COUNT, PORTRAITS_GFX_OFFSET, PORTRAITS_PALETTE_OFFSET, VwfFontMetadata,
    extract_font_vwf, extract_portraits,
};

use kit_pack::PackKind;
use pendulum_schema::PackManifest;

/// The `mod.json` of a locally extracted `base` content pack.
pub fn base_pack_manifest(info: &RomInfo) -> PackManifest {
    PackManifest::try_new(
        "base",
        "Extracted Base Campaign",
        env!("CARGO_PKG_VERSION"),
        PackKind::Base,
    )
    .expect("built-in base pack id and crate version are valid")
    .with_authors(vec!["User-Supplied ROM".to_string()])
    .with_description(format!(
        "Locally extracted base pack (ROM checksum 0x{:04X}, sha256 {}...).",
        info.rom_checksum,
        &info.sha256[..12.min(info.sha256.len())]
    ))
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
            map_mode: 0x31,
            rom_checksum: 0x1234,
            rom_complement: 0xEDCB,
            computed_checksum: 0x1234,
            checksum_valid: true,
            is_known_us_v1: false,
        };
        let manifest = base_pack_manifest(&info);
        assert_eq!(manifest.version.to_string(), env!("CARGO_PKG_VERSION"));
        let json = serde_json::to_string(&manifest).expect("serialize manifest");
        assert!(json.contains("\"id\":\"base\""));
        assert!(json.contains("\"kind\":\"base\""));
        assert!(json.contains("0x1234"));
    }
}
