//! Pendulum content on reborn-kit's pack engine.
//!
//! One path serves the game, `validate`, the mod manager and hot reload:
//! [`PackSet`] opens pack folders and asks the kit's resolver for the load
//! order (the only owner of order and precedence), [`PackSet::mount`] loads
//! that order through the kit (`mod.json`, root files, overlay `patches/`
//! and `assets/`, `$add`/`$delete`, shapes, unordered conflicts), and
//! [`ContentStack::load_database`] decodes the composed documents and runs
//! Pendulum's own rules (`vfs_validate`) on the merged tables.

mod bounded_source;
mod decode;
#[cfg(test)]
mod kit_tests;
mod packs;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use kit_diag::SourceMap;
use kit_pack::loader::{AssetFile, Content, StackFingerprint};
use kit_pack::report::{KitPackError, KitPackErrorKind, Report};
use kit_pack::resolver::ResolvedPlan;
use kit_pack::saves::{AssetPattern, PresentationPolicy, SavePlan, save_plan};
use kit_pack::source::{RelPath, SourceError};
use pendulum_schema::spec::SCRIPTS_DIR;
use pendulum_schema::{
    CharacterDef, DialogueEntry, EndingDef, EnemyAiDef, EnemyDef, EraDef, FlagDef, ItemDef, MapDef,
    MinigameDef, PackManifest, PaletteDef, ShopDef, SpriteAnimDef, TechDef,
};
use thiserror::Error;

use crate::mod_runtime::{PendulumModRuntime, pendulum_host_capabilities};
use crate::ppu_overlay::validate_map_layer_configs;
use crate::presentation::{CompiledPresentation, PresentationIssue, compile_stack_presentation};
use crate::rules::{CompiledRules, RulesIssue, compile_stack_rules};
use crate::script::{ScriptError, ScriptProgram};
use crate::sim::{SimError, WorldSim, validate_map_tile_copy};
use crate::vfs_validate::{
    validate_database_tables, validate_endings, validate_eras_and_maps,
    validate_map_bottom_blank_rows, validate_map_exits, validate_map_hdma, validate_map_mode7,
    validate_map_tile_animations, validate_map_wind_hazard, validate_map_wind_hazard_targets,
    validate_minigames, validate_script_references,
};
use crate::wasm_providers::{StagedWasmProvider, WasmProviderIssue, stage_stack_wasm_providers};

pub use bounded_source::{
    BoundedPackSource, BoundedPlanError, MAX_PACK_ASSET_BYTES, load_bounded_plan,
};
pub use packs::{FoundPack, PackSet, describe_adjustments, describe_plan, has_unreadable_packs};

#[cfg(test)]
pub(crate) use decode::decode_counts;
pub(crate) use decode::{family_docs, table};

#[derive(Debug, Error)]
pub enum ContentError {
    /// A folder given as a pack has no valid `mod.json` (a legacy `pack.json`
    /// is named as such).
    #[error("pack folder {dir}: {error}")]
    Open {
        dir: PathBuf,
        error: Box<KitPackError>,
    },
    /// One or more JSON documents sit in a nested subfolder under a flat
    /// document directory (`data/dialogue`, `maps`, `palettes`, or `sprites`).
    #[error("{}", format_nested_documents(files))]
    NestedDocuments { files: Vec<(PathBuf, String)> },
    /// The resolver refused the load order (dependencies, conflicts, rule
    /// violations, more than one root).
    #[error("{message}")]
    LoadOrder {
        plan: Box<ResolvedPlan>,
        message: String,
    },
    /// The pack engine refused the packs: layout, JSON syntax, shapes,
    /// `$add` of an existing id, an edit or `$delete` of a missing one,
    /// unordered conflicts. Every error, located.
    #[error("{rendered}")]
    Pack {
        findings: Vec<PackFinding>,
        rendered: String,
    },
    /// A composed document does not decode as Pendulum's type.
    #[error("document '{doc}' does not decode: {message}")]
    Decode { doc: String, message: String },
    /// Two documents of one family declare the same `id`.
    #[error("{doc} '{id}' is declared by more than one file")]
    DuplicateId { doc: String, id: String },
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse script {path}: {source}")]
    Script {
        path: PathBuf,
        #[source]
        source: ScriptError,
    },
    /// One or more `rules/*.json` `kit-expr` formula or rule table errors.
    #[error("{}", format_rules_issues(issues))]
    Rules { issues: Vec<RulesIssue> },
    /// One or more `rules/*.json` `wasm_providers` errors.
    #[error("{}", format_wasm_issues(issues))]
    Wasm { issues: Vec<WasmProviderIssue> },
    /// One or more `themes/*.json` or `audio_cues/*.json` presentation errors.
    #[error("{}", format_presentation_issues(issues))]
    Presentation { issues: Vec<PresentationIssue> },
    /// World simulation initialization failed while booting a mounted stack.
    #[error(transparent)]
    Sim(#[from] SimError),
    #[error("entry map '{0}' was not found in any mounted pack")]
    MissingEntryMap(String),
    #[error("character '{character}' references missing tech '{tech}'")]
    MissingTech { character: String, tech: String },
    #[error("character '{character}' cannot learn tech '{tech}' via TP progression")]
    InvalidLearnableTech { character: String, tech: String },
    #[error("tech '{tech}' requires missing tech '{required}'")]
    MissingRequiredTech { tech: String, required: String },
    #[error("tech '{tech}' references missing participant '{character}'")]
    MissingTechParticipant { tech: String, character: String },
    #[error("tech '{tech}' lists duplicate participant '{character}'")]
    DuplicateTechParticipant { tech: String, character: String },
    #[error("tech '{tech}' participant_mp_costs length does not match participants length")]
    InvalidTechMpCosts { tech: String },
    #[error("character '{character}' references missing starting equipment '{item}'")]
    MissingStartingEquipment { character: String, item: String },
    #[error("character '{character}' cannot equip starting equipment '{item}'")]
    InvalidStartingEquipment { character: String, item: String },
    #[error("enemy '{enemy}' references missing item '{item}'")]
    MissingDropItem { enemy: String, item: String },
    #[error("enemy '{enemy}' references missing AI script '{ai_script}'")]
    MissingEnemyAi { enemy: String, ai_script: String },
    #[error("enemy AI '{ai_script}' has invalid rule: {reason}")]
    InvalidEnemyAi { ai_script: String, reason: String },
    #[error("shop '{shop}' references missing item '{item}'")]
    MissingShopItem { shop: String, item: String },
    #[error("script '{script}' encounter '{encounter}' references missing field actor '{actor}'")]
    MissingFieldActor {
        script: String,
        encounter: String,
        actor: String,
    },
    #[error("script '{script}' encounter '{encounter}' references missing enemy '{enemy}'")]
    MissingEnemy {
        script: String,
        encounter: String,
        enemy: String,
    },
    #[error("script '{script}' references missing shop '{shop}'")]
    MissingShop { script: String, shop: String },
    #[error("era '{era}' references missing overworld map '{map}'")]
    MissingEraMap { era: String, map: String },
    #[error("era '{era}' references missing spawn '{spawn}' on map '{map}'")]
    MissingEraSpawn {
        era: String,
        map: String,
        spawn: String,
    },
    #[error("map '{map}' references unknown era '{era}'")]
    UnknownMapEra { map: String, era: String },
    #[error("map '{map}' exit '{exit}' targets missing map '{target}'")]
    MissingExitMap {
        map: String,
        exit: String,
        target: String,
    },
    #[error("map '{map}' exit '{exit}' targets missing spawn '{spawn}' on map '{target}'")]
    MissingExitSpawn {
        map: String,
        exit: String,
        target: String,
        spawn: String,
    },
    #[error("script '{script}' references missing era '{era}'")]
    MissingEra { script: String, era: String },
    #[error("map '{map}' has invalid Mode 7 configuration: {reason}")]
    InvalidMode7Config { map: String, reason: String },
    #[error("map '{map}' has invalid wind hazard configuration: {reason}")]
    InvalidWindHazardConfig { map: String, reason: String },
    #[error("minigame '{minigame}' is invalid: {reason}")]
    InvalidMinigame { minigame: String, reason: String },
    #[error("script '{script}' references missing minigame '{minigame}'")]
    MissingMinigame { script: String, minigame: String },
    #[error("enemy '{enemy}' has invalid phase transition: {reason}")]
    InvalidEnemyPhase { enemy: String, reason: String },
    #[error("HDMA target '{target}' has invalid configuration: {reason}")]
    InvalidHdmaConfig { target: String, reason: String },
    #[error("ending '{ending}' is invalid: {reason}")]
    InvalidEnding { ending: String, reason: String },
    #[error("script '{script}' references missing ending '{ending}'")]
    MissingEnding { script: String, ending: String },
    #[error("map '{map}' has invalid tile animation: {reason}")]
    InvalidTileAnimation { map: String, reason: String },
    #[error("map '{map}' has invalid bottom_blank_rows {rows} (must be <= {max})")]
    InvalidBottomBlankRows { map: String, rows: u8, max: u8 },
    #[error("map '{map}' layer '{layer}' has invalid overlay/tileset config: {reason}")]
    InvalidLayerOverlay {
        map: String,
        layer: String,
        reason: String,
    },
    #[error("map '{map}' has invalid tile copy configuration: {reason}")]
    InvalidTileCopy { map: String, reason: String },
    #[error("script '{script}' has invalid copy_tiles for map '{map}': {reason}")]
    InvalidScriptTileCopy {
        script: String,
        map: String,
        reason: String,
    },
}

impl ContentError {
    /// Whether a folder was refused for still holding the old `pack.json`.
    pub fn is_legacy_manifest(&self) -> bool {
        matches!(self, Self::Open { error, .. }
            if matches!(*error.kind, KitPackErrorKind::LegacyManifest { .. }))
    }

    pub(crate) fn pack(report: Report, sources: &SourceMap) -> Self {
        let rendered = report.render(sources);
        let findings = report
            .errors
            .into_iter()
            .map(|error| PackFinding::locate(error, sources))
            .collect();
        Self::Pack { findings, rendered }
    }
}

fn format_nested_documents(files: &[(PathBuf, String)]) -> String {
    files
        .iter()
        .map(|(file, message)| format!("{}: {message}", file.display()))
        .collect::<Vec<_>>()
        .join("; ")
}

fn format_rules_issues(issues: &[RulesIssue]) -> String {
    issues
        .iter()
        .map(|issue| match &issue.doc {
            Some(doc) => format!("{doc}: {}", issue.message),
            None => issue.message.clone(),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn format_wasm_issues(issues: &[WasmProviderIssue]) -> String {
    issues
        .iter()
        .map(|issue| match &issue.doc {
            Some(doc) => format!("{doc}: {}", issue.message),
            None => issue.message.clone(),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn format_presentation_issues(issues: &[PresentationIssue]) -> String {
    issues
        .iter()
        .map(|issue| match &issue.doc {
            Some(doc) => format!("{doc}: {}", issue.message),
            None => issue.message.clone(),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// One error of the pack engine with the file, line and column it names.
#[derive(Debug, Clone)]
pub struct PackFinding {
    pub error: KitPackError,
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub source_line: Option<String>,
}

impl PackFinding {
    fn locate(error: KitPackError, sources: &SourceMap) -> Self {
        let at = error
            .at
            .as_ref()
            .and_then(|at| Some((at, sources.file(at.file)?)));
        let Some((at, file)) = at else {
            return Self {
                error,
                file: None,
                line: None,
                column: None,
                source_line: None,
            };
        };
        let (line, column) = kit_diag::line_col(&file.text, at.span.start);
        Self {
            file: Some(Path::new(&file.source_label).join(&file.path)),
            line: Some(line),
            column: Some(column),
            source_line: file.text.lines().nth(line - 1).map(str::to_owned),
            error,
        }
    }
}

/// One mounted pack: its folder and `mod.json`.
#[derive(Debug, Clone)]
pub struct MountedPack {
    pub root: PathBuf,
    pub manifest: PackManifest,
}

/// Mounted content: the packs in load order (root first) and what the kit
/// composed from them.
#[derive(Debug)]
pub struct ContentStack {
    packs: Vec<MountedPack>,
    manifest_files: Vec<kit_diag::FileId>,
    content: Content,
    sources: SourceMap,
    staged_wasm: OnceLock<Arc<Vec<Arc<StagedWasmProvider>>>>,
}

/// Merged, ready-to-simulate database produced by [`ContentStack::load_database`].
#[derive(Debug, Clone)]
pub struct GameDatabase {
    pub pack_ids: Vec<String>,
    pub entry_map: String,
    pub entry_spawn: Option<String>,
    pub characters: BTreeMap<String, CharacterDef>,
    pub enemies: BTreeMap<String, EnemyDef>,
    pub enemy_ai: BTreeMap<String, EnemyAiDef>,
    pub techs: BTreeMap<String, TechDef>,
    pub items: BTreeMap<String, ItemDef>,
    pub shops: BTreeMap<String, ShopDef>,
    pub eras: BTreeMap<String, EraDef>,
    pub minigames: BTreeMap<String, MinigameDef>,
    pub endings: BTreeMap<String, EndingDef>,
    pub flags: BTreeMap<String, FlagDef>,
    pub dialogue: BTreeMap<String, DialogueEntry>,
    pub maps: BTreeMap<String, MapDef>,
    pub scripts: BTreeMap<String, ScriptProgram>,
    pub palettes: BTreeMap<String, PaletteDef>,
    pub sprite_anims: BTreeMap<String, SpriteAnimDef>,
    pub rules: CompiledRules,
    pub presentation: CompiledPresentation,
}

/// Assets that only change how the game looks or sounds: an overlay made
/// of nothing else keeps the player's vanilla save folder.
///
/// Note: `wasm/*.wasm` is deliberately excluded so any WASM gameplay provider
/// always isolates saves (`SaveScope::Profile`).
pub const PRESENTATION: PresentationPolicy = PresentationPolicy {
    patterns: &[
        AssetPattern {
            dir: "tilesets",
            extensions: &["png"],
        },
        AssetPattern {
            dir: "sprites",
            extensions: &["png"],
        },
        AssetPattern {
            dir: "fonts",
            extensions: &["ttf", "otf", "png"],
        },
        AssetPattern {
            dir: "shaders",
            extensions: &["wgsl"],
        },
        AssetPattern {
            dir: "audio/music",
            extensions: &["spc", "ogg", "flac", "wav"],
        },
        AssetPattern {
            dir: "audio/ambient",
            extensions: &["spc", "ogg", "flac", "wav"],
        },
        // The SPC sound-effect banks and their manifest only feed the audio
        // router.
        AssetPattern {
            dir: "audio/sfx",
            extensions: &["spc", "ogg", "flac", "wav", "brr", "bin", "json"],
        },
    ],
};

/// Decoded record tables shared between [`ContentStack::load_database`] and
/// multi-error validation so callers do not decode the same tables twice.
pub(crate) struct DecodedTables {
    pub(crate) characters: BTreeMap<String, CharacterDef>,
    pub(crate) enemies: BTreeMap<String, EnemyDef>,
    pub(crate) enemy_ai: BTreeMap<String, EnemyAiDef>,
    pub(crate) techs: BTreeMap<String, TechDef>,
    pub(crate) items: BTreeMap<String, ItemDef>,
    pub(crate) shops: BTreeMap<String, ShopDef>,
    pub(crate) eras: BTreeMap<String, EraDef>,
    pub(crate) minigames: BTreeMap<String, MinigameDef>,
    pub(crate) endings: BTreeMap<String, EndingDef>,
    pub(crate) flags: BTreeMap<String, FlagDef>,
    pub(crate) dialogue: BTreeMap<String, DialogueEntry>,
}

impl DecodedTables {
    fn validate(&self) -> Result<(), ContentError> {
        validate_database_tables(
            &self.characters,
            &self.enemies,
            &self.enemy_ai,
            &self.techs,
            &self.items,
            &self.shops,
        )?;
        validate_endings(&self.endings, &self.characters, &self.flags)
    }
}

fn validate_maps_against_tables(
    maps: &BTreeMap<String, MapDef>,
    tables: &DecodedTables,
) -> Result<(), ContentError> {
    for map in maps.values() {
        validate_map_bottom_blank_rows(map)?;
        validate_map_mode7(map)?;
        validate_map_wind_hazard(map)?;
        validate_map_hdma(map)?;
        validate_map_tile_animations(map)?;
        validate_map_layer_configs(map)?;
        validate_map_tile_copy(map)?;
    }
    validate_eras_and_maps(&tables.eras, maps)?;
    validate_map_exits(maps)?;
    validate_map_wind_hazard_targets(maps)?;
    validate_minigames(&tables.minigames, &tables.items, maps)
}

fn validate_scripts_against_tables(
    scripts: &BTreeMap<String, ScriptProgram>,
    maps: &BTreeMap<String, MapDef>,
    tables: &DecodedTables,
) -> Result<(), ContentError> {
    let script_tables = crate::vfs_validate::ScriptTables {
        enemies: &tables.enemies,
        shops: &tables.shops,
        eras: &tables.eras,
        minigames: &tables.minigames,
        maps,
        endings: &tables.endings,
    };
    for (script_id, program) in scripts {
        for (handler, ops) in program.handlers() {
            validate_script_references(script_id, handler, ops, &script_tables)?;
        }
    }
    Ok(())
}

impl ContentStack {
    /// Mounts pack folders in the player's order: a base or sandbox folder is
    /// the root, a total conversion replaces it, and overlays load in the
    /// order given, subject to the resolver's rules (a folder breaking one is
    /// refused with the suggested order).
    pub fn mount<I, P>(pack_dirs: I) -> Result<Self, ContentError>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let set = PackSet::open_dirs(pack_dirs)?;
        let plan = set.plan_in_order();
        set.mount(&plan)
    }

    /// Packs in load order, root first.
    pub fn packs(&self) -> &[MountedPack] {
        &self.packs
    }

    /// Manifest file ids belong to this mount even if a mod is edited on disk.
    pub(crate) fn manifest_files(&self) -> impl Iterator<Item = (&MountedPack, kit_diag::FileId)> {
        self.packs.iter().zip(self.manifest_files.iter().copied())
    }

    /// Source label of mounted layer `layer` (`0` = root, `1+` = overlays) in
    /// [`Self::sources`].
    pub(crate) fn layer_source_label(&self, layer: usize) -> Option<&str> {
        let id = *self.manifest_files.get(layer)?;
        Some(self.sources.file(id)?.source_label.as_str())
    }

    /// The kit's composed content (documents, assets, provenance).
    pub fn content(&self) -> &Content {
        &self.content
    }

    /// Files the kit read, for rendering locations.
    pub fn sources(&self) -> &SourceMap {
        &self.sources
    }

    fn asset_path(&self, asset: &AssetFile<'_>) -> PathBuf {
        self.packs[asset.layer].root.join(asset.file.as_str())
    }

    /// Deterministic SHA-256 fingerprint of this mounted pack stack.
    pub fn stack_fingerprint(&self) -> Result<StackFingerprint, SourceError> {
        self.content.stack_fingerprint()
    }

    /// The folder holding the asset at pack path `rel` in the latest pack
    /// that supplies it (a root's own file, or an overlay's `assets/<rel>`).
    pub fn resolve_file(&self, rel_path: impl AsRef<Path>) -> Option<PathBuf> {
        let rel = RelPath::parse(rel_path.as_ref().to_str()?).ok()?;
        let asset = self.content.asset(&rel)?;
        Some(self.asset_path(&asset))
    }

    /// Every pack's file for the asset at pack path `rel`, latest pack first,
    /// as `(layer, file)`: for callers that fall back to an earlier pack's
    /// copy when the latest one turns out unusable.
    pub fn asset_layers(&self, rel_path: &str) -> Vec<(usize, PathBuf)> {
        let Ok(rel) = RelPath::parse(rel_path) else {
            return Vec::new();
        };
        self.content
            .asset_layers(&rel)
            .into_iter()
            .map(|asset| (asset.layer, self.asset_path(&asset)))
            .collect()
    }

    /// The first of `candidates` (asset pack paths in preference order) that
    /// the latest pack supplies: a later pack's file beats an earlier pack's
    /// even when the earlier file is a preferred candidate.
    pub fn resolve_latest<S: AsRef<str>>(&self, candidates: &[S]) -> Option<PathBuf> {
        let parsed: Vec<RelPath> = candidates
            .iter()
            .filter_map(|rel| RelPath::parse(rel.as_ref()).ok())
            .collect();
        let refs: Vec<&RelPath> = parsed.iter().collect();
        self.content
            .resolve_candidates(&refs)
            .map(|asset| self.asset_path(&asset))
    }

    /// Every layer supplying any of `candidates`, latest layer first, picking
    /// the first matching candidate in preference order within each layer.
    pub fn resolve_candidate_layers<S: AsRef<str>>(
        &self,
        candidates: &[S],
    ) -> Vec<(usize, PathBuf)> {
        let parsed: Vec<RelPath> = candidates
            .iter()
            .filter_map(|rel| RelPath::parse(rel.as_ref()).ok())
            .collect();
        let refs: Vec<&RelPath> = parsed.iter().collect();
        self.content
            .resolve_candidate_layers(&refs)
            .into_iter()
            .map(|asset| (asset.layer, self.asset_path(&asset)))
            .collect()
    }

    /// Every `(layer, file)` supplying any of `candidates`, latest layer first
    /// and in candidate preference order within each layer.
    pub fn resolve_all_candidates<S: AsRef<str>>(&self, candidates: &[S]) -> Vec<(usize, PathBuf)> {
        let parsed: Vec<RelPath> = candidates
            .iter()
            .filter_map(|rel| RelPath::parse(rel.as_ref()).ok())
            .collect();
        let refs: Vec<&RelPath> = parsed.iter().collect();
        self.content
            .resolve_all_candidates(&refs)
            .into_iter()
            .map(|asset| (asset.layer, self.asset_path(&asset)))
            .collect()
    }

    /// Reads every `(layer, file, bytes_result)` supplying any of `candidates`
    /// through this stack's bounded [`BoundedPackSource`] (no raw `fs::read`).
    pub fn read_all_candidate_assets<S: AsRef<str>>(
        &self,
        candidates: &[S],
    ) -> Vec<(usize, PathBuf, Result<Vec<u8>, SourceError>)> {
        let parsed: Vec<RelPath> = candidates
            .iter()
            .filter_map(|rel| RelPath::parse(rel.as_ref()).ok())
            .collect();
        let refs: Vec<&RelPath> = parsed.iter().collect();
        self.content
            .resolve_all_candidates(&refs)
            .into_iter()
            .map(|asset| (asset.layer, self.asset_path(&asset), asset.read()))
            .collect()
    }

    /// Reads an asset at pack path `rel_path` through this stack's bounded
    /// [`BoundedPackSource`].
    pub fn read_asset_bytes(
        &self,
        rel_path: impl AsRef<Path>,
    ) -> Option<Result<Vec<u8>, SourceError>> {
        let rel = RelPath::parse(rel_path.as_ref().to_str()?).ok()?;
        let asset = self.content.asset(&rel)?;
        Some(asset.read())
    }

    /// Reads a resolved on-disk file belonging to one of this stack's mounted
    /// packs through `kit_io::open_regular_under_root` bounded by
    /// [`MAX_PACK_ASSET_BYTES`], or falls back to a bounded nonblocking regular
    /// file read when `path` is outside mounted pack roots (e.g. unit test tmp
    /// fixtures).
    pub fn read_bounded_regular_file(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<Vec<u8>, std::io::Error> {
        use std::io::Read as _;
        let file = self
            .packs
            .iter()
            .find_map(|pack| {
                let rel = path.strip_prefix(&pack.root).ok()?;
                let segs: Option<Vec<&str>> = rel
                    .components()
                    .map(|c| match c {
                        std::path::Component::Normal(s) => s.to_str(),
                        _ => None,
                    })
                    .collect();
                let segs = segs?;
                (!segs.is_empty()).then(|| kit_io::open_regular_under_root(&pack.root, &segs))
            })
            .unwrap_or_else(|| kit_io::open_regular_nonblocking(path))
            .map_err(|err| std::io::Error::other(err.to_string()))?;
        let meta = file.metadata()?;
        if meta.len() > max_bytes as u64 {
            return Err(std::io::Error::other(format!(
                "file '{}' is {} bytes, exceeding maximum of {max_bytes} bytes",
                path.display(),
                meta.len()
            )));
        }
        let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
        file.take(max_bytes as u64 + 1).read_to_end(&mut buf)?;
        if buf.len() > max_bytes {
            return Err(std::io::Error::other(format!(
                "file '{}' is {} bytes, exceeding maximum of {max_bytes} bytes",
                path.display(),
                buf.len()
            )));
        }
        Ok(buf)
    }

    /// Reads every `.script` asset under `scripts/` through this stack's
    /// bounded [`BoundedPackSource`].
    pub(crate) fn read_script_sources(
        &self,
    ) -> Vec<(String, PathBuf, Result<String, std::io::Error>)> {
        let Ok(dir) = RelPath::parse(SCRIPTS_DIR) else {
            return Vec::new();
        };
        self.content
            .assets_in_dir(&dir)
            .into_iter()
            .filter_map(|(rel, asset)| {
                let stem = rel.file_name().strip_suffix("script")?.strip_suffix('.')?;
                let path = self.asset_path(&asset);
                let text = asset
                    .read()
                    .map_err(|err| std::io::Error::other(err.to_string()))
                    .and_then(|bytes| {
                        String::from_utf8(bytes).map_err(|err| {
                            std::io::Error::new(std::io::ErrorKind::InvalidData, err)
                        })
                    });
                Some((stem.to_owned(), path, text))
            })
            .collect()
    }

    /// Every asset directly under `dir` with extension `ext`, by file stem,
    /// each from the latest pack that supplies it.
    pub fn asset_files(&self, dir: &str, ext: &str) -> BTreeMap<String, PathBuf> {
        let Ok(dir) = RelPath::parse(dir) else {
            return BTreeMap::new();
        };
        self.content
            .assets_in_dir(&dir)
            .into_iter()
            .filter_map(|(path, asset)| {
                let stem = path.file_name().strip_suffix(ext)?.strip_suffix('.')?;
                Some((stem.to_owned(), self.asset_path(&asset)))
            })
            .collect()
    }

    /// Where this pack set's saves belong, decided by the kit from what the
    /// packs actually touched: the vanilla folder for the base alone (or with
    /// art-only overlays), an isolated profile otherwise.
    pub fn save_plan(&self) -> SavePlan {
        save_plan(&self.content, &PRESENTATION)
    }

    /// The save folder for this pack set below `saves_root`.
    pub fn save_dir(&self, saves_root: &Path) -> PathBuf {
        kit_pack::saves::save_dir(saves_root, &self.save_plan().scope)
    }

    /// Stages, validates, and caches compiled WASM providers for this stack so
    /// boot activates the exact verified modules staged during validation
    /// without re-reading `.wasm` files from disk.
    pub(crate) fn stage_and_cache_wasm_providers(
        &self,
        host_caps: &BTreeSet<String>,
    ) -> Result<Arc<Vec<Arc<StagedWasmProvider>>>, Vec<WasmProviderIssue>> {
        let is_default_caps = *host_caps == pendulum_host_capabilities();
        if is_default_caps && let Some(cached) = self.staged_wasm.get() {
            return Ok(Arc::clone(cached));
        }
        let staged = Arc::new(stage_stack_wasm_providers(
            &self.content,
            &self.packs,
            host_caps,
        )?);
        if is_default_caps {
            let _ = self.staged_wasm.set(Arc::clone(&staged));
        }
        Ok(staged)
    }

    /// Decodes every composed document and runs Pendulum's rules on them.
    pub fn load_database(&self) -> Result<GameDatabase, ContentError> {
        let c = &self.content;
        let tables = DecodedTables {
            characters: decode::table(c, "characters")?,
            enemies: decode::table(c, "enemies")?,
            enemy_ai: decode::table(c, "enemy_ai")?,
            techs: decode::table(c, "techs")?,
            items: decode::table(c, "items")?,
            shops: decode::table(c, "shops")?,
            eras: decode::table(c, "eras")?,
            minigames: decode::table(c, "minigames")?,
            endings: decode::table(c, "endings")?,
            flags: decode::table(c, "flags")?,
            dialogue: decode::table(c, "dialogue")?,
        };
        self.assemble_database(
            tables,
            || decode::family_values(c, "maps", |m: &MapDef| m.id.clone()),
            || self.load_script_programs(),
            || decode::family_values(c, "palettes", |p: &PaletteDef| p.id.clone()),
            || decode::family_values(c, "sprite_anims", |a: &SpriteAnimDef| a.id.clone()),
            || compile_stack_rules(c).map_err(|issues| ContentError::Rules { issues }),
            || {
                compile_stack_presentation(c)
                    .map_err(|issues| ContentError::Presentation { issues })
            },
            || {
                self.stage_and_cache_wasm_providers(&pendulum_host_capabilities())
                    .map(|_| ())
                    .map_err(|issues| ContentError::Wasm { issues })
            },
        )
    }

    /// Boots a [`WorldSim`] from `db` and attaches a [`PendulumModRuntime`]
    /// constructed from this mounted pack stack (including any declared
    /// sandboxed WASM providers).
    pub fn boot_world_sim(&self, db: GameDatabase) -> Result<WorldSim, ContentError> {
        let mut sim = WorldSim::new(db)?;
        let runtime = PendulumModRuntime::from_content_stack(self, &pendulum_host_capabilities())
            .map_err(|err| match err {
            crate::mod_runtime::ModRuntimeInitError::Wasm { issues } => {
                ContentError::Wasm { issues }
            }
            other => ContentError::Wasm {
                issues: vec![WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: None,
                    layer: None,
                    message: other.to_string(),
                }],
            },
        })?;
        sim.attach_mod_runtime(runtime);
        Ok(sim)
    }

    fn load_script_programs(&self) -> Result<BTreeMap<String, ScriptProgram>, ContentError> {
        let mut scripts = BTreeMap::new();
        for (stem, path, src_res) in self.read_script_sources() {
            let src = src_res.map_err(|source| ContentError::Io {
                path: path.clone(),
                source,
            })?;
            let program = ScriptProgram::parse(&src)
                .map_err(|source| ContentError::Script { path, source })?;
            scripts.insert(stem, program);
        }
        Ok(scripts)
    }

    /// Keep a single boot path and error order. A direct load decodes each
    /// family on demand. The validator supplies its already decoded values.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn assemble_database(
        &self,
        tables: DecodedTables,
        maps: impl FnOnce() -> Result<BTreeMap<String, MapDef>, ContentError>,
        scripts: impl FnOnce() -> Result<BTreeMap<String, ScriptProgram>, ContentError>,
        palettes: impl FnOnce() -> Result<BTreeMap<String, PaletteDef>, ContentError>,
        sprite_anims: impl FnOnce() -> Result<BTreeMap<String, SpriteAnimDef>, ContentError>,
        rules: impl FnOnce() -> Result<CompiledRules, ContentError>,
        presentation: impl FnOnce() -> Result<CompiledPresentation, ContentError>,
        wasm_check: impl FnOnce() -> Result<(), ContentError>,
    ) -> Result<GameDatabase, ContentError> {
        tables.validate()?;
        let maps = maps()?;
        validate_maps_against_tables(&maps, &tables)?;
        let scripts = scripts()?;
        validate_scripts_against_tables(&scripts, &maps, &tables)?;
        let palettes = palettes()?;
        let sprite_anims = sprite_anims()?;
        let rules = rules()?;
        let presentation = presentation()?;
        wasm_check()?;

        let entry_map = self
            .packs
            .iter()
            .rev()
            .find_map(|p| p.manifest.game.entry_map.clone())
            .or_else(|| maps.keys().next().cloned())
            .ok_or_else(|| ContentError::MissingEntryMap("<none>".to_string()))?;
        if !maps.contains_key(&entry_map) {
            return Err(ContentError::MissingEntryMap(entry_map));
        }
        let entry_spawn = self
            .packs
            .iter()
            .rev()
            .find_map(|p| p.manifest.game.entry_spawn.clone());

        Ok(GameDatabase {
            pack_ids: self
                .packs
                .iter()
                .map(|p| p.manifest.id.to_string())
                .collect(),
            entry_map,
            entry_spawn,
            characters: tables.characters,
            enemies: tables.enemies,
            enemy_ai: tables.enemy_ai,
            techs: tables.techs,
            items: tables.items,
            shops: tables.shops,
            eras: tables.eras,
            minigames: tables.minigames,
            endings: tables.endings,
            flags: tables.flags,
            dialogue: tables.dialogue,
            maps,
            scripts,
            palettes,
            sprite_anims,
            rules,
            presentation,
        })
    }
}
