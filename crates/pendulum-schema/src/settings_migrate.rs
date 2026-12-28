//! `settings.json` versions: the version 1 layout (`version`, `pack_order`)
//! and its upgrade to reborn-kit's shared file (`format_version` 2, with the
//! mod list in `mods` and [`PlayerSettings`] in `game`), whose JSON Schema
//! `kit_settings::settings_schema` builds around [`PlayerSettings`]'s own.
//!
//! An upgrade never discards the player's settings: a `pack_order` entry that
//! names no pack on this machine stays in the mod list, where the resolver
//! reports it as stale instead of the whole file being set aside.

use kit_diag::DecodeMode;
use kit_pack::manifest::{PackId, PackKind};
use kit_pack::resolver::ModEntry;
use kit_settings::{
    Chain, GameSettings, KnownPack, MigrationContext, MigrationError, ModSettings, Settings,
};
use serde::Deserialize;

use crate::settings::{
    AudioSettings, GameplaySettings, GraphicsSettings, InputBindings, PlayerSettings,
};

/// The version 1 layout. Its writer ignored unknown keys, so it decodes
/// leniently.
#[derive(Debug, Clone, Deserialize)]
pub struct PlayerSettingsV1 {
    #[serde(default)]
    pub graphics: GraphicsSettings,
    #[serde(default)]
    pub audio: AudioSettings,
    #[serde(default)]
    pub gameplay: GameplaySettings,
    #[serde(default)]
    pub input: InputBindings,
    /// Active packs, earliest first, by id or folder path.
    #[serde(default = "default_pack_order")]
    pub pack_order: Vec<String>,
}

fn default_pack_order() -> Vec<String> {
    vec!["sandbox".to_owned()]
}

/// A mod list made explicit: `listed` packs enabled in that order, then every
/// other discovered total conversion or overlay disabled, so nothing the
/// player did not list switches on.
pub struct ExplicitMods {
    /// Root and entries.
    pub mods: ModSettings,
    /// Listed folder paths that name no discovered pack (packs mounted from
    /// elsewhere), kept as places to look at the next launch.
    pub extra_pack_dirs: Vec<String>,
}

/// Builds the explicit mod list for `listed` (pack ids or folder paths, root
/// first) against the packs `cx` discovered. The first listed base or
/// sandbox pack is the root (a later one is dropped: one root loads); an
/// unknown id stays as an enabled entry for the resolver to report.
pub fn explicit_mods(listed: &[String], cx: &MigrationContext) -> ExplicitMods {
    let mut root: Option<PackId> = None;
    let mut entries: Vec<ModEntry> = Vec::new();
    let mut extra_pack_dirs = Vec::new();
    let push = |entries: &mut Vec<ModEntry>, id: PackId| {
        if !entries.iter().any(|e| e.id == id) {
            entries.push(ModEntry { id, enabled: true });
        }
    };
    for raw in listed {
        match cx.find(raw) {
            Some(pack) => match pack.kind {
                PackKind::Base | PackKind::Sandbox => {
                    root.get_or_insert_with(|| pack.id.clone());
                }
                PackKind::TotalConversion | PackKind::Overlay => {
                    push(&mut entries, pack.id.clone())
                }
            },
            None => match PackId::new(raw) {
                Ok(id) => push(&mut entries, id),
                Err(_) => extra_pack_dirs.push(raw.clone()),
            },
        }
    }
    include_disabled(&mut entries, cx);
    ExplicitMods {
        mods: ModSettings { root, entries },
        extra_pack_dirs,
    }
}

/// Append unlisted overlays and total conversions as disabled entries,
/// keeping the existing order and choices.
pub fn include_disabled(entries: &mut Vec<ModEntry>, cx: &MigrationContext) {
    include_disabled_packs(entries, &cx.packs);
}

/// Append unlisted overlays and total conversions from `packs` as disabled
/// entries, keeping the existing order and choices.
pub fn include_disabled_packs(entries: &mut Vec<ModEntry>, packs: &[KnownPack]) {
    let mut rest: Vec<&PackId> = packs
        .iter()
        .filter(|p| matches!(p.kind, PackKind::TotalConversion | PackKind::Overlay))
        .map(|p| &p.id)
        .filter(|id| !entries.iter().any(|e| e.id == **id))
        .collect();
    rest.sort();
    rest.dedup();
    entries.extend(rest.into_iter().map(|id| ModEntry {
        id: id.clone(),
        enabled: false,
    }));
}

fn v1_to_unified(
    v1: PlayerSettingsV1,
    cx: &MigrationContext,
) -> Result<Settings<PlayerSettings>, MigrationError> {
    let explicit = explicit_mods(&v1.pack_order, cx);
    Ok(Settings::new(
        explicit.mods,
        PlayerSettings {
            graphics: v1.graphics,
            audio: v1.audio,
            gameplay: v1.gameplay,
            input: v1.input,
            extra_pack_dirs: explicit.extra_pack_dirs,
        },
    ))
}

impl GameSettings for PlayerSettings {
    const LEGACY_VERSION_KEY: Option<&'static str> = Some("version");
    const MISSING_VERSION: Option<u32> = Some(1);
    const INITIAL_MODS: Option<fn(&MigrationContext) -> ModSettings> =
        Some(|cx| explicit_mods(&[], cx).mods);

    fn migrations() -> Chain<Settings<Self>> {
        Chain::<PlayerSettingsV1>::start(1, DecodeMode::Lenient)
            .then::<Settings<Self>>(DecodeMode::Strict, v1_to_unified)
    }

    /// The `game` block's schema with every definition inlined: the kit
    /// embeds it below the file's root, where a `#/$defs/...` reference would
    /// resolve against the whole file.
    fn schema() -> serde_json::Value {
        kit_settings::inline_game_schema::<Self>()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use kit_settings::KnownPack;

    use super::*;

    fn known(id: &str, kind: PackKind, path: &str) -> KnownPack {
        KnownPack {
            id: PackId::new(id).unwrap(),
            kind,
            path: PathBuf::from(path),
            enabled_by_default: true,
        }
    }

    fn cx() -> MigrationContext {
        MigrationContext {
            packs: vec![
                known("base", PackKind::Base, "/game/packs/base"),
                known("sandbox", PackKind::Sandbox, "/game/packs/sandbox"),
                known(
                    "template",
                    PackKind::TotalConversion,
                    "/game/packs/template",
                ),
                known("hard_mode", PackKind::Overlay, "/game/packs/hard_mode"),
                known("recolor", PackKind::Overlay, "/game/packs/recolor"),
            ],
        }
    }

    fn entry(id: &str, enabled: bool) -> ModEntry {
        ModEntry {
            id: PackId::new(id).unwrap(),
            enabled,
        }
    }

    #[test]
    fn listed_packs_are_enabled_in_order_and_the_rest_disabled() {
        let listed = ["base", "recolor", "/game/packs/hard_mode"].map(String::from);
        let explicit = explicit_mods(&listed, &cx());
        assert_eq!(
            explicit.mods.root.as_ref().map(PackId::as_str),
            Some("base")
        );
        assert_eq!(
            explicit.mods.entries,
            [
                entry("recolor", true),
                entry("hard_mode", true),
                entry("template", false)
            ]
        );
        assert!(explicit.extra_pack_dirs.is_empty());
    }

    #[test]
    fn nothing_listed_disables_every_discovered_mod() {
        let explicit = explicit_mods(&[], &cx());
        assert_eq!(explicit.mods.root, None);
        assert!(explicit.mods.entries.iter().all(|e| !e.enabled));
        assert_eq!(explicit.mods.entries.len(), 3);
    }

    #[test]
    fn unknown_packs_are_kept_for_the_resolver_to_report() {
        let listed = ["sandbox", "gone_mod", "/elsewhere/old pack", "base"].map(String::from);
        let explicit = explicit_mods(&listed, &cx());
        assert_eq!(
            explicit.mods.root.as_ref().map(PackId::as_str),
            Some("sandbox")
        );
        assert_eq!(explicit.mods.entries[0], entry("gone_mod", true));
        assert_eq!(explicit.extra_pack_dirs, ["/elsewhere/old pack"]);
    }
}
