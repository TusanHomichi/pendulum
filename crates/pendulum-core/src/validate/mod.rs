mod maps;
mod script_refs;
mod tables;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use kit_pack::FileRole;
use kit_pack::report::KitPackErrorKind;
use kit_pack::source::RelPath;
use pendulum_schema::spec::{DIALOGUE, FAMILIES, TABLES};
use pendulum_schema::{
    CharacterDef, DialogueEntry, EndingDef, EnemyAiDef, EnemyDef, EraDef, FlagDef, ItemDef, MapDef,
    MinigameDef, PackManifest, PaletteDef, ShopDef, SpriteAnimDef, TechDef,
};
use serde::de::DeserializeOwned;

use crate::diagnostics::{Diagnostic, ValidationReport, suggest_closest};
use crate::script::{
    ScriptHandlerKind, SpannedHandlerTarget, SpannedScriptOp, parse_spanned_with_diagnostics,
};
use crate::vfs::{ContentError, ContentStack, PackFinding, PackSet, describe_plan, family_docs};

use maps::{validate_entry_points, validate_maps};
use script_refs::{
    ScriptFileAst, ValidationDb, build_bound_script_context, collect_set_flags_from_ops,
    validate_script_ast,
};
use tables::{
    validate_characters, validate_endings_multi, validate_enemies, validate_enemy_ai,
    validate_eras, validate_minigames_multi, validate_shops, validate_techs,
};

pub(super) struct PackInput {
    pub(super) manifest_path: PathBuf,
    pub(super) manifest_text: String,
    pub(super) manifest: PackManifest,
}

/// A merged record with the file that last wrote it (for locating rule
/// diagnostics).
pub(super) struct SourcedRecord<T> {
    pub(super) value: T,
    pub(super) file: PathBuf,
    pub(super) text: String,
}

pub(super) struct LoadedTable<T> {
    pub(super) entries: BTreeMap<String, SourcedRecord<T>>,
    pub(super) ok: bool,
}

impl<T> Default for LoadedTable<T> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            ok: true,
        }
    }
}

pub(super) struct ParsedScriptFile {
    pub(super) path: PathBuf,
    pub(super) raw_lines: Vec<String>,
    pub(super) spanned_handlers: BTreeMap<(ScriptHandlerKind, String), Vec<SpannedScriptOp>>,
    pub(super) handler_targets: Vec<SpannedHandlerTarget>,
}

/// Validates an ordered list of content packs and collects all structural,
/// syntax, and cross-reference diagnostics without stopping at the first
/// error.
///
/// The packs mount exactly as the game mounts them ([`PackSet`], the kit's
/// resolver and loader); the kit's checker reports every pack-level error
/// (manifests, layout, JSON, shapes, `$add`/`$delete`, conflicts), and when
/// the packs compose, Pendulum's rules run on the merged tables.
pub fn validate_packs<I, P>(pack_dirs: I) -> ValidationReport
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    let dirs: Vec<PathBuf> = pack_dirs
        .into_iter()
        .map(|p| p.as_ref().to_path_buf())
        .collect();
    let mut diags = Vec::new();
    if dirs.is_empty() {
        diags.push(Diagnostic::error(
            "vfs.no_packs",
            "no content packs provided",
        ));
        return ValidationReport {
            pack_ids: Vec::new(),
            diagnostics: diags,
        };
    }
    let set = match PackSet::open_dirs(&dirs) {
        Ok(set) => set,
        Err(err) => {
            diags.extend(content_error_diagnostics(err));
            return ValidationReport {
                pack_ids: Vec::new(),
                diagnostics: diags,
            };
        }
    };
    let plan = set.plan_in_order();
    validate_plan(set, &plan).0
}

/// Validates `plan` over `set` as [`validate_packs`] does, and hands back the
/// mounted stack when the packs compose (whether or not Pendulum's rules
/// pass), so a caller can mount exactly what it validated.
pub fn validate_plan(
    set: PackSet,
    plan: &kit_pack::resolver::ResolvedPlan,
) -> (ValidationReport, Option<ContentStack>) {
    let mut diags = Vec::new();
    let pack_ids: Vec<String> = if plan.load_order.is_empty() {
        set.found()
            .iter()
            .map(|f| f.pack.manifest.id.to_string())
            .collect()
    } else {
        plan.load_order.iter().map(ToString::to_string).collect()
    };
    let stack = match set.check(plan) {
        Ok(stack) => stack,
        Err(err) => {
            diags.extend(content_error_diagnostics(err));
            let report = ValidationReport {
                pack_ids,
                diagnostics: diags,
            };
            return (report, None);
        }
    };
    validate_rules(&stack, &mut diags);
    let report = ValidationReport {
        pack_ids,
        diagnostics: diags,
    };
    (report, Some(stack))
}

/// Diagnostics for a mount the kit refused.
fn content_error_diagnostics(err: ContentError) -> Vec<Diagnostic> {
    match err {
        ContentError::Open { dir, error } => {
            let file = match *error.kind {
                KitPackErrorKind::LegacyManifest { found } => found,
                _ => kit_pack::manifest::MANIFEST_FILE,
            };
            vec![
                Diagnostic::error(pack_code(&error.kind), error.to_string())
                    .with_file(dir.join(file)),
            ]
        }
        ContentError::NestedDocuments { files } => files
            .into_iter()
            .map(|(file, message)| Diagnostic::error("vfs.layout", message).with_file(file))
            .collect(),
        ContentError::LoadOrder { plan, .. } => {
            vec![Diagnostic::error("vfs.load_order", describe_plan(&plan))]
        }
        ContentError::Pack { findings, .. } => findings.into_iter().map(finding).collect(),
        other => vec![Diagnostic::error("vfs.pack", other.to_string())],
    }
}

fn finding(f: PackFinding) -> Diagnostic {
    let mut diag = Diagnostic::error(pack_code(&f.error.kind), f.error.to_string());
    if let Some(file) = f.file {
        diag = diag.with_file(file);
    }
    if let (Some(line), Some(column)) = (f.line, f.column) {
        diag = diag.with_location(line, column, 1, f.source_line);
    }
    diag
}

/// A stable diagnostic code for each kind of pack-engine error.
fn pack_code(kind: &KitPackErrorKind) -> &'static str {
    use kit_pack::error::PatchErrorKind as P;
    match kind {
        KitPackErrorKind::Source(_) => "vfs.io",
        KitPackErrorKind::Syntax(_) => "vfs.json",
        KitPackErrorKind::Decode(_) => "vfs.schema",
        KitPackErrorKind::InvalidPackId { .. } => "vfs.invalid_pack_id",
        KitPackErrorKind::MissingManifest
        | KitPackErrorKind::LegacyManifest { .. }
        | KitPackErrorKind::ManifestNotObject
        | KitPackErrorKind::UnsupportedSchemaVersion { .. }
        | KitPackErrorKind::InvalidVersion { .. }
        | KitPackErrorKind::GameBlockNotObject
        | KitPackErrorKind::WrongGame { .. }
        | KitPackErrorKind::Relation { .. } => "vfs.manifest",
        KitPackErrorKind::BadLoadOrder { .. } => "vfs.load_order",
        KitPackErrorKind::UnknownPatchTarget { .. }
        | KitPackErrorKind::DocumentAsAsset { .. }
        | KitPackErrorKind::UnexpectedFile { .. }
        | KitPackErrorKind::MissingRequiredDoc { .. } => "vfs.layout",
        KitPackErrorKind::Patch(P::UnknownKey | P::UnknownDeleteKey) => "vfs.unknown_id",
        KitPackErrorKind::Patch(P::AddExisting { .. }) => "vfs.add_existing",
        KitPackErrorKind::Patch(P::DuplicateKeyAcrossFiles(_) | P::DuplicateKey) => {
            "vfs.duplicate_id"
        }
        KitPackErrorKind::Patch(_) => "vfs.schema",
        KitPackErrorKind::Conflict { .. } | KitPackErrorKind::AssetConflict(_) => "vfs.conflict",
        KitPackErrorKind::Constraint(_) => "vfs.missing_reference",
        _ => "vfs.pack",
    }
}

/// Pendulum's rules over the composed tables, each finding located in the
/// file that last wrote the record.
fn validate_rules(stack: &ContentStack, diags: &mut Vec<Diagnostic>) {
    let packs: Vec<PackInput> = stack
        .packs()
        .iter()
        .map(|p| {
            let manifest_path = p.root.join(kit_pack::manifest::MANIFEST_FILE);
            PackInput {
                manifest_text: fs::read_to_string(&manifest_path).unwrap_or_default(),
                manifest_path,
                manifest: p.manifest.clone(),
            }
        })
        .collect();

    let characters: LoadedTable<CharacterDef> = load_record_table(stack, "characters", diags);
    let enemies: LoadedTable<EnemyDef> = load_record_table(stack, "enemies", diags);
    let enemy_ai: LoadedTable<EnemyAiDef> = load_record_table(stack, "enemy_ai", diags);
    let techs: LoadedTable<TechDef> = load_record_table(stack, "techs", diags);
    let items: LoadedTable<ItemDef> = load_record_table(stack, "items", diags);
    let shops: LoadedTable<ShopDef> = load_record_table(stack, "shops", diags);
    let eras: LoadedTable<EraDef> = load_record_table(stack, "eras", diags);
    let minigames: LoadedTable<MinigameDef> = load_record_table(stack, "minigames", diags);
    let endings: LoadedTable<EndingDef> = load_record_table(stack, "endings", diags);
    let flags: LoadedTable<FlagDef> = load_record_table(stack, "flags", diags);
    let dialogue: LoadedTable<DialogueEntry> = load_record_table(stack, DIALOGUE.0, diags);

    let maps = load_family(stack, "maps", "map", |m: &MapDef| m.id.clone(), diags);
    let palettes = load_family(
        stack,
        "palettes",
        "palette",
        |p: &PaletteDef| p.id.clone(),
        diags,
    );
    let _sprite_anims = load_family(
        stack,
        "sprite_anims",
        "sprite animation",
        |anim: &SpriteAnimDef| anim.id.clone(),
        diags,
    );

    let scripts = load_scripts(stack, diags);

    validate_entry_points(&packs, &maps, diags);
    validate_characters(&characters, &techs, &items, diags);
    validate_techs(&techs, &characters, diags);
    validate_enemies(&enemies, &enemy_ai, &items, diags);
    validate_enemy_ai(&enemy_ai, &enemies, &techs, diags);
    validate_shops(&shops, &items, diags);
    validate_maps(&maps, &eras, &palettes, &scripts, diags);
    validate_eras(&eras, &maps, diags);
    validate_minigames_multi(&minigames, &items, &maps, diags);
    validate_endings_multi(&endings, &characters, &flags, diags);

    let mut known_flags: BTreeSet<String> = flags.entries.keys().cloned().collect();
    for era in eras.entries.values() {
        if let Some(flag) = &era.value.unlock_flag {
            known_flags.insert(flag.clone());
        }
    }
    for mg in minigames.entries.values() {
        if let Some(flag) = &mg.value.win_flag {
            known_flags.insert(flag.clone());
        }
        if let Some(flag) = &mg.value.result_flag {
            known_flags.insert(flag.clone());
        }
    }
    for map in maps.entries.values() {
        if let Some(wh) = &map.value.wind_hazard
            && let Some(flag) = &wh.calm_flag
        {
            known_flags.insert(flag.clone());
        }
    }
    for parsed in scripts.values() {
        for ops in parsed.spanned_handlers.values() {
            collect_set_flags_from_ops(ops, &mut known_flags);
        }
    }

    let bound_by_script = build_bound_script_context(&maps);
    let db = ValidationDb {
        dialogue: &dialogue,
        items: &items,
        characters: &characters,
        enemies: &enemies,
        shops: &shops,
        eras: &eras,
        minigames: &minigames,
        endings: &endings,
        maps: &maps,
        known_flags: &known_flags,
    };
    for (script_id, parsed) in &scripts {
        let ops: Vec<&SpannedScriptOp> = parsed
            .spanned_handlers
            .values()
            .flat_map(|v| v.iter())
            .collect();
        let ast = ScriptFileAst {
            id: script_id,
            path: &parsed.path,
            raw_lines: parsed.raw_lines.iter().map(String::as_str).collect(),
            handler_targets: &parsed.handler_targets,
            ops,
        };
        let bound = bound_by_script.get(script_id);
        validate_script_ast(&ast, &db, bound, diags);
    }
}

/// The files that wrote document targets matching `owns`, latest pack
/// first: overlay patches (and added family members), then the root's own
/// files.
fn writer_files(stack: &ContentStack, owns: impl Fn(&RelPath) -> bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for (pack, files) in stack.packs().iter().zip(&stack.content().packs).rev() {
        let mut layer: Vec<PathBuf> = files
            .files
            .iter()
            .filter(|f| matches!(f.role, FileRole::Doc | FileRole::Patch | FileRole::Added))
            .filter(|f| owns(&f.target))
            .map(|f| pack.root.join(f.path.as_str()))
            .collect();
        layer.sort();
        out.extend(layer);
    }
    out
}

fn read_json(path: &Path) -> Option<(String, serde_json::Value)> {
    let text = fs::read_to_string(path).ok()?;
    let value = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok()?;
    Some((text, value))
}

/// Whether a table file or patch writes record `id` (directly, or under
/// `$add`).
fn writes_record(value: &serde_json::Value, id: &str) -> bool {
    value.get(id).is_some() || value.get("$add").and_then(|a| a.get(id)).is_some()
}

fn load_record_table<T: DeserializeOwned>(
    stack: &ContentStack,
    doc: &str,
    diags: &mut Vec<Diagnostic>,
) -> LoadedTable<T> {
    let mut table = LoadedTable::default();
    let records: BTreeMap<String, T> = match crate::vfs::table(stack.content(), doc) {
        Ok(records) => records,
        Err(err) => {
            diags.push(Diagnostic::error("vfs.schema", err.to_string()));
            table.ok = false;
            return table;
        }
    };
    let placement = TABLES
        .iter()
        .find(|(name, _)| *name == doc)
        .map(|(_, file)| *file);
    let files: Vec<(PathBuf, String, serde_json::Value)> =
        writer_files(stack, |target| match placement {
            Some(file) => target.as_str() == file,
            None => target.strip_dir(DIALOGUE.1).is_some(),
        })
        .into_iter()
        .filter_map(|path| read_json(&path).map(|(text, value)| (path, text, value)))
        .collect();
    for (id, value) in records {
        let (file, text) = files
            .iter()
            .find(|(_, _, json)| writes_record(json, &id))
            .map(|(path, text, _)| (path.clone(), text.clone()))
            .unwrap_or_default();
        table
            .entries
            .insert(id, SourcedRecord { value, file, text });
    }
    table
}

fn load_family<T, F>(
    stack: &ContentStack,
    family: &str,
    id_label: &str,
    key_fn: F,
    diags: &mut Vec<Diagnostic>,
) -> LoadedTable<T>
where
    T: DeserializeOwned,
    F: Fn(&T) -> String,
{
    debug_assert!(FAMILIES.iter().any(|(doc, _)| *doc == family));
    let mut table = LoadedTable::default();
    let docs: Vec<(String, T)> = match family_docs(stack.content(), family) {
        Ok(docs) => docs,
        Err(err) => {
            diags.push(Diagnostic::error("vfs.schema", err.to_string()));
            table.ok = false;
            return table;
        }
    };
    for (doc, value) in docs {
        let file = writer_files(stack, |target| target.as_str() == doc)
            .into_iter()
            .next()
            .unwrap_or_default();
        let text = fs::read_to_string(&file).unwrap_or_default();
        let id = key_fn(&value);
        if let Some(prev) = table.entries.get(&id) {
            diags.push(diag_at_json_key(
                "vfs.duplicate_id",
                format!(
                    "duplicate {id_label} id '{id}' also defined in '{}'",
                    prev.file.display()
                ),
                &file,
                &text,
                "id",
                None,
            ));
            continue;
        }
        table
            .entries
            .insert(id, SourcedRecord { value, file, text });
    }
    table
}

fn load_scripts(
    stack: &ContentStack,
    diags: &mut Vec<Diagnostic>,
) -> BTreeMap<String, ParsedScriptFile> {
    let mut scripts = BTreeMap::new();
    for (stem, path) in stack.asset_files(pendulum_schema::spec::SCRIPTS_DIR, "script") {
        let src = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(err) => {
                diags.push(
                    Diagnostic::error(
                        "vfs.io",
                        format!("failed to read {}: {err}", path.display()),
                    )
                    .with_file(&path),
                );
                continue;
            }
        };
        let parsed = parse_spanned_with_diagnostics(&src, Some(&path));
        diags.extend(parsed.diagnostics);
        scripts.insert(
            stem,
            ParsedScriptFile {
                path,
                raw_lines: src.lines().map(str::to_string).collect(),
                spanned_handlers: parsed.spanned_handlers,
                handler_targets: parsed.handler_targets,
            },
        );
    }
    scripts
}

pub(super) fn find_json_key_location(
    text: &str,
    key: &str,
) -> Option<(usize, usize, usize, String)> {
    let prop_needle = format!("\"{key}\":");
    for (idx, raw_line) in text.lines().enumerate() {
        if let Some(byte_pos) = raw_line.find(&prop_needle) {
            let col = raw_line[..byte_pos].chars().count() + 1;
            return Some((idx + 1, col, key.chars().count() + 2, raw_line.to_string()));
        }
    }
    let fallback_needle = format!("\"{key}\"");
    for (idx, raw_line) in text.lines().enumerate() {
        if let Some(byte_pos) = raw_line.find(&fallback_needle) {
            let col = raw_line[..byte_pos].chars().count() + 1;
            return Some((
                idx + 1,
                col,
                fallback_needle.chars().count(),
                raw_line.to_string(),
            ));
        }
    }
    None
}

pub(super) fn diag_at_json_key(
    code: &str,
    message: String,
    file: &Path,
    text: &str,
    key: &str,
    suggestion: Option<String>,
) -> Diagnostic {
    let mut diag = Diagnostic::error(code, message).with_file(file);
    if let Some((line, col, len, src)) = find_json_key_location(text, key) {
        diag = diag.with_location(line, col, len, Some(src));
    }
    if let Some(help) = suggestion {
        diag = diag.with_suggestion(help);
    }
    diag
}

pub(super) fn suggest_help<'a, I>(needle: &str, candidates: I) -> Option<String>
where
    I: IntoIterator<Item = &'a str>,
{
    suggest_closest(needle, candidates).map(|m| format!("did you mean `{m}`?"))
}
