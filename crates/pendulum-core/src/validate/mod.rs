mod locate;
mod maps;
mod script_refs;
mod tables;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use kit_diag::FileId;
use kit_pack::report::KitPackErrorKind;
use pendulum_schema::spec::DIALOGUE;
use pendulum_schema::{
    CharacterDef, DialogueEntry, EndingDef, EnemyAiDef, EnemyDef, EraDef, FlagDef, ItemDef, MapDef,
    MinigameDef, PackManifest, PaletteDef, ShopDef, SpriteAnimDef, TechDef,
};
use serde::de::DeserializeOwned;

use crate::diagnostics::{Diagnostic, ValidationReport, suggest_closest};
use crate::mod_runtime::pendulum_host_capabilities;
use crate::presentation::{
    HEADLESS_POST_CRT_FALLBACK_WGSL, compile_stack_presentation,
    load_stack_shader_overrides_bounded, pendulum_shader_slots,
};
use crate::rules::compile_stack_rules;
use crate::script::{
    ScriptHandlerKind, ScriptProgram, SpannedHandlerTarget, SpannedScriptOp,
    parse_spanned_with_diagnostics,
};
use crate::vfs::{
    ContentError, ContentStack, DecodedTables, GameDatabase, PackFinding, PackSet, family_docs,
};

use locate::{AttrCandidate, JsonStep, SourceLocator};
use maps::{validate_entry_points, validate_maps};
use script_refs::{
    ScriptFileAst, ValidationDb, build_bound_script_context, collect_set_flags_from_ops,
    validate_script_ast,
};
use tables::{
    validate_characters, validate_endings_multi, validate_enemies, validate_enemy_ai,
    validate_eras, validate_minigames_multi, validate_shops, validate_techs,
};

/// A mounted pack stack paired with the [`GameDatabase`] decoded during
/// validation so callers do not decode every document (including compact
/// `MapDef`s) a second time. [`ContentStack`] itself retains no decoded maps.
#[derive(Debug)]
pub struct ValidatedMount {
    stack: ContentStack,
    database: Result<GameDatabase, ContentError>,
}

impl ValidatedMount {
    /// Mounted pack stack (retaining only kit-pack's compact content).
    pub fn stack(&self) -> &ContentStack {
        &self.stack
    }

    /// Consumes this mount into the mounted [`ContentStack`] and the
    /// [`GameDatabase`] decoded during validation (or the error
    /// [`ContentStack::load_database`] would have returned).
    pub fn into_parts(self) -> Result<(ContentStack, GameDatabase), ContentError> {
        Ok((self.stack, self.database?))
    }

    /// Consumes this mount into the mounted [`ContentStack`] and the raw
    /// database assembly result, preserving the composed stack even when a
    /// game-rule check failed.
    pub fn into_stack_and_database(self) -> (ContentStack, Result<GameDatabase, ContentError>) {
        (self.stack, self.database)
    }
}

pub(super) struct PackInput<'a> {
    pub(super) manifest_file: FileId,
    pub(super) manifest_path: PathBuf,
    pub(super) manifest: &'a PackManifest,
}

/// A composed record retaining only its logical document name; file and span
/// attribution are resolved lazily via [`SourceLocator`] when a diagnostic fires.
pub(super) struct SourcedRecord<'s, T> {
    pub(super) value: T,
    pub(super) doc: Cow<'s, str>,
}

pub(super) struct LoadedTable<'s, T> {
    pub(super) entries: BTreeMap<String, SourcedRecord<'s, T>>,
    pub(super) ok: bool,
    pub(super) first_error: Option<ContentError>,
}

impl<T> Default for LoadedTable<'_, T> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            ok: true,
            first_error: None,
        }
    }
}

impl<T> LoadedTable<'_, T> {
    fn into_values(self) -> Result<BTreeMap<String, T>, ContentError> {
        if let Some(err) = self.first_error {
            return Err(err);
        }
        Ok(self
            .entries
            .into_iter()
            .map(|(k, rec)| (k, rec.value))
            .collect())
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
    validate_dirs_inner(pack_dirs, false).0
}

/// Validates an ordered list of content packs as [`validate_packs`] does, and
/// hands back the mounted stack paired with the database decoded during
/// validation so a caller can boot or hot-reload the exact bytes it validated
/// without mounting or decoding maps twice.
pub fn validate_and_mount<I, P>(pack_dirs: I) -> (ValidationReport, Option<ValidatedMount>)
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    validate_dirs_inner(pack_dirs, true)
}

fn validate_dirs_inner<I, P>(
    pack_dirs: I,
    build_database: bool,
) -> (ValidationReport, Option<ValidatedMount>)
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
        return (
            ValidationReport {
                pack_ids: Vec::new(),
                diagnostics: diags,
            },
            None,
        );
    }
    let set = match PackSet::open_dirs(&dirs) {
        Ok(set) => set,
        Err(err) => {
            diags.extend(content_error_diagnostics(err));
            return (
                ValidationReport {
                    pack_ids: Vec::new(),
                    diagnostics: diags,
                },
                None,
            );
        }
    };
    let plan = set.plan_in_order();
    validate_plan_inner(set, &plan, build_database)
}

/// Validates `plan` over `set` as [`validate_packs`] does, and hands back the
/// mounted stack and decoded database when the packs compose (whether or not
/// Pendulum's rules pass), so a caller can mount exactly what it validated
/// without decoding documents twice.
pub fn validate_plan(
    set: PackSet,
    plan: &kit_pack::resolver::ResolvedPlan,
) -> (ValidationReport, Option<ValidatedMount>) {
    validate_plan_inner(set, plan, true)
}

fn validate_plan_inner(
    set: PackSet,
    plan: &kit_pack::resolver::ResolvedPlan,
    build_database: bool,
) -> (ValidationReport, Option<ValidatedMount>) {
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
    let database = validate_rules(&stack, &mut diags, build_database);
    let report = ValidationReport {
        pack_ids,
        diagnostics: diags,
    };
    let mounted = database.map(|database| ValidatedMount { stack, database });
    (report, mounted)
}

/// Diagnostics for a mount the kit refused.
fn content_error_diagnostics(err: ContentError) -> Vec<Diagnostic> {
    match err {
        ContentError::Open { dir, error } => {
            let file = match &*error.kind {
                KitPackErrorKind::LegacyManifest { found } => dir.join(found),
                KitPackErrorKind::Source(source) => match source.path.as_deref() {
                    Some(rel) if !rel.is_empty() => dir.join(rel),
                    _ => dir.join(kit_pack::manifest::MANIFEST_FILE),
                },
                _ => dir.join(kit_pack::manifest::MANIFEST_FILE),
            };
            vec![Diagnostic::error(pack_code(&error.kind), error.to_string()).with_file(file)]
        }
        ContentError::NestedDocuments { files } => files
            .into_iter()
            .map(|(file, message)| Diagnostic::error("vfs.layout", message).with_file(file))
            .collect(),
        ContentError::LoadOrder { message, .. } => {
            vec![Diagnostic::error("vfs.load_order", message)]
        }
        ContentError::Pack { findings, .. } => findings.into_iter().map(finding).collect(),
        ContentError::Rules { issues } => issues
            .into_iter()
            .map(|issue| Diagnostic::error(issue.code, issue.message))
            .collect(),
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

/// Pendulum's rules over the composed tables, each finding attributed to the
/// mounted pack file and token that wrote the offending record or field.
/// Boot and reload also assemble a [`GameDatabase`]
/// without decoding them a second time.
pub(crate) fn validate_rules(
    stack: &ContentStack,
    diags: &mut Vec<Diagnostic>,
    build_database: bool,
) -> Option<Result<GameDatabase, ContentError>> {
    let locator = SourceLocator::new(stack);
    let packs: Vec<_> = stack
        .manifest_files()
        .map(|(pack, manifest_file)| PackInput {
            manifest_file,
            manifest_path: pack.root.join(kit_pack::manifest::MANIFEST_FILE),
            manifest: &pack.manifest,
        })
        .collect();

    let characters: LoadedTable<'_, CharacterDef> = load_record_table(stack, "characters", diags);
    let enemies: LoadedTable<'_, EnemyDef> = load_record_table(stack, "enemies", diags);
    let enemy_ai: LoadedTable<'_, EnemyAiDef> = load_record_table(stack, "enemy_ai", diags);
    let techs: LoadedTable<'_, TechDef> = load_record_table(stack, "techs", diags);
    let items: LoadedTable<'_, ItemDef> = load_record_table(stack, "items", diags);
    let shops: LoadedTable<'_, ShopDef> = load_record_table(stack, "shops", diags);
    let eras: LoadedTable<'_, EraDef> = load_record_table(stack, "eras", diags);
    let minigames: LoadedTable<'_, MinigameDef> = load_record_table(stack, "minigames", diags);
    let endings: LoadedTable<'_, EndingDef> = load_record_table(stack, "endings", diags);
    let flags: LoadedTable<'_, FlagDef> = load_record_table(stack, "flags", diags);
    let dialogue: LoadedTable<'_, DialogueEntry> = load_record_table(stack, DIALOGUE.0, diags);

    let maps = load_family(
        stack,
        &locator,
        "maps",
        "map",
        |m: &MapDef| m.id.clone(),
        diags,
    );
    let palettes = load_family(
        stack,
        &locator,
        "palettes",
        "palette",
        |p: &PaletteDef| p.id.clone(),
        diags,
    );
    let sprite_anims = load_family(
        stack,
        &locator,
        "sprite_anims",
        "sprite animation",
        |anim: &SpriteAnimDef| anim.id.clone(),
        diags,
    );

    let (scripts, script_programs) = load_scripts(stack, diags);
    let compiled_rules = match compile_stack_rules(stack.content()) {
        Ok(compiled) => Ok(compiled),
        Err(issues) => {
            for issue in &issues {
                let mut diag = Diagnostic::error(issue.code, issue.message.clone());
                if let Some(doc) = &issue.doc
                    && let Some(path) = doc_physical_path(stack, doc, issue.layer)
                {
                    diag = diag.with_file(path);
                }
                diags.push(diag);
            }
            Err(ContentError::Rules { issues })
        }
    };
    let wasm_check = match stack.stage_and_cache_wasm_providers(&pendulum_host_capabilities()) {
        Ok(_) => Ok(()),
        Err(issues) => {
            for issue in &issues {
                let mut diag = Diagnostic::error(issue.code, issue.message.clone());
                if let Some(doc) = &issue.doc
                    && let Some(path) = doc_physical_path(stack, doc, issue.layer)
                {
                    diag = diag.with_file(path);
                }
                diags.push(diag);
            }
            Err(ContentError::Wasm { issues })
        }
    };
    let compiled_presentation = match compile_stack_presentation(stack.content()) {
        Ok(pres) => Ok(pres),
        Err(issues) => {
            for issue in &issues {
                let mut diag = Diagnostic::error(issue.code, issue.message.clone());
                if let Some(doc) = &issue.doc
                    && let Some(path) = doc_physical_path(stack, doc, issue.layer)
                {
                    diag = diag.with_file(path);
                }
                diags.push(diag);
            }
            Err(ContentError::Presentation { issues })
        }
    };
    let shader_outcome = load_stack_shader_overrides_bounded(
        stack.content(),
        stack.packs(),
        pendulum_shader_slots(HEADLESS_POST_CRT_FALLBACK_WGSL),
    );
    for load_err in &shader_outcome.load_errors {
        let mut diag = Diagnostic::warning(
            "vfs.shader",
            format!(
                "shader override `{}` from pack `{}` fell back to built-in shader: {}",
                load_err.slot_id, load_err.owner, load_err.message
            ),
        );
        if let Some(path) = stack.resolve_file(&load_err.asset_path) {
            diag = diag.with_file(path);
        }
        diags.push(diag);
    }
    for shader_diag in shader_outcome.registry.diagnostics() {
        let reasons: Vec<String> = shader_diag.errors.iter().map(ToString::to_string).collect();
        let mut diag = Diagnostic::warning(
            "vfs.shader",
            format!(
                "shader override `{}` from pack `{}` fell back to built-in shader: {}",
                shader_diag.slot_id,
                shader_diag.owner,
                reasons.join("; ")
            ),
        );
        if let Some(path) = stack.resolve_file(format!("shaders/{}.wgsl", shader_diag.slot_id)) {
            diag = diag.with_file(path);
        }
        diags.push(diag);
    }

    validate_entry_points(&locator, &packs, &maps, diags);
    validate_characters(&locator, &characters, &techs, &items, diags);
    validate_techs(&locator, &techs, &characters, diags);
    validate_enemies(&locator, &enemies, &enemy_ai, &items, diags);
    validate_enemy_ai(&locator, &enemy_ai, &enemies, &techs, diags);
    validate_shops(&locator, &shops, &items, diags);
    validate_maps(&locator, &maps, &eras, &palettes, &scripts, diags);
    validate_eras(&locator, &eras, &maps, diags);
    validate_minigames_multi(&locator, &minigames, &items, &maps, diags);
    validate_endings_multi(&locator, &endings, &characters, &flags, diags);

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

    let mut known_sprites: BTreeSet<String> = sprite_anims.entries.keys().cloned().collect();
    known_sprites.insert("trigger".to_string());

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
        sprites_ok: sprite_anims.ok,
        known_sprites: &known_sprites,
    };
    for (script_id, parsed) in &scripts {
        let ast = ScriptFileAst {
            id: script_id,
            path: &parsed.path,
            raw_lines: parsed.raw_lines.iter().map(String::as_str).collect(),
            handler_targets: &parsed.handler_targets,
            handlers: &parsed.spanned_handlers,
        };
        let bound = bound_by_script.get(script_id);
        validate_script_ast(&ast, &db, bound, diags);
    }

    build_database.then(|| {
        let tables = DecodedTables {
            characters: characters.into_values()?,
            enemies: enemies.into_values()?,
            enemy_ai: enemy_ai.into_values()?,
            techs: techs.into_values()?,
            items: items.into_values()?,
            shops: shops.into_values()?,
            eras: eras.into_values()?,
            minigames: minigames.into_values()?,
            endings: endings.into_values()?,
            flags: flags.into_values()?,
            dialogue: dialogue.into_values()?,
        };
        stack.assemble_database(
            tables,
            || maps.into_values(),
            || script_programs,
            || palettes.into_values(),
            || sprite_anims.into_values(),
            || compiled_rules,
            || compiled_presentation,
            || wasm_check,
        )
    })
}

fn doc_physical_path(
    stack: &ContentStack,
    doc: &str,
    preferred_layer: Option<usize>,
) -> Option<PathBuf> {
    use kit_pack::loader::FileRole;
    if let Some(layer) = preferred_layer
        && let Some(pack_files) = stack.content().packs.get(layer)
        && let Some(file) = pack_files.files.iter().find(|f| {
            f.target.as_str() == doc
                && matches!(f.role, FileRole::Doc | FileRole::Added | FileRole::Patch)
        })
    {
        return stack
            .packs()
            .get(layer)
            .map(|mounted| mounted.root.join(file.path.as_str()));
    }
    for (layer, pack_files) in stack.content().packs.iter().enumerate().rev() {
        if let Some(file) = pack_files.files.iter().find(|f| {
            f.target.as_str() == doc
                && matches!(f.role, FileRole::Doc | FileRole::Added | FileRole::Patch)
        }) {
            return stack
                .packs()
                .get(layer)
                .map(|mounted| mounted.root.join(file.path.as_str()));
        }
    }
    None
}

fn load_record_table<'s, T: DeserializeOwned>(
    stack: &ContentStack,
    doc: &'s str,
    diags: &mut Vec<Diagnostic>,
) -> LoadedTable<'s, T> {
    let mut table = LoadedTable::default();
    let records: BTreeMap<String, T> = match crate::vfs::table(stack.content(), doc) {
        Ok(records) => records,
        Err(err) => {
            diags.push(Diagnostic::error("vfs.schema", err.to_string()));
            table.ok = false;
            table.first_error = Some(err);
            return table;
        }
    };
    for (id, value) in records {
        table.entries.insert(
            id,
            SourcedRecord {
                value,
                doc: Cow::Borrowed(doc),
            },
        );
    }
    table
}

fn load_family<'s, T, F>(
    stack: &ContentStack,
    locator: &SourceLocator<'_>,
    family: &str,
    id_label: &str,
    key_fn: F,
    diags: &mut Vec<Diagnostic>,
) -> LoadedTable<'s, T>
where
    T: DeserializeOwned,
    F: Fn(&T) -> String,
{
    let mut table = LoadedTable::default();
    let docs: Vec<(String, T)> = match family_docs(stack.content(), family) {
        Ok(docs) => docs,
        Err(err) => {
            diags.push(Diagnostic::error("vfs.schema", err.to_string()));
            table.ok = false;
            table.first_error = Some(err);
            return table;
        }
    };
    for (doc, value) in docs {
        let id = key_fn(&value);
        if let Some(prev) = table.entries.get(&id) {
            let prev_file = locator
                .document_field_file(&prev.doc, "id")
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| prev.doc.to_string());
            let id_field = ["id"];
            let id_step = [JsonStep::Field("id")];
            let cand = [AttrCandidate::field_key(&id_field, &id_step)];
            diags.push(locator.diag_document(
                &doc,
                "vfs.duplicate_id",
                format!("duplicate {id_label} id '{id}' also defined in '{prev_file}'"),
                &cand,
                None,
            ));
            table
                .first_error
                .get_or_insert_with(|| ContentError::DuplicateId {
                    doc: family.to_owned(),
                    id,
                });
            continue;
        }
        table.entries.insert(
            id,
            SourcedRecord {
                value,
                doc: Cow::Owned(doc),
            },
        );
    }
    table
}

fn load_scripts(
    stack: &ContentStack,
    diags: &mut Vec<Diagnostic>,
) -> (
    BTreeMap<String, ParsedScriptFile>,
    Result<BTreeMap<String, ScriptProgram>, ContentError>,
) {
    let mut scripts = BTreeMap::new();
    let mut programs = BTreeMap::new();
    let mut first_error: Option<ContentError> = None;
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
                first_error.get_or_insert_with(|| ContentError::Io {
                    path: path.clone(),
                    source: err,
                });
                continue;
            }
        };
        let parsed = parse_spanned_with_diagnostics(&src, Some(&path));
        if first_error.is_none() {
            match ScriptProgram::from_diagnostics(parsed.program, &parsed.diagnostics) {
                Ok(program) => {
                    programs.insert(stem.clone(), program);
                }
                Err(source) => {
                    first_error = Some(ContentError::Script {
                        path: path.clone(),
                        source,
                    });
                }
            }
        }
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
    let programs = match first_error {
        Some(err) => Err(err),
        None => Ok(programs),
    };
    (scripts, programs)
}

pub(super) fn suggest_help<'a, I>(needle: &str, candidates: I) -> Option<String>
where
    I: IntoIterator<Item = &'a str>,
{
    suggest_closest(needle, candidates).map(|m| format!("did you mean `{m}`?"))
}
