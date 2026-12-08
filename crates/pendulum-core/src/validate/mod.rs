mod maps;
mod script_refs;
mod tables;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use pendulum_schema::{
    CharacterDef, DialogueEntry, EndingDef, EnemyAiDef, EnemyDef, EraDef, FlagDef, ItemDef, MapDef,
    MinigameDef, PackManifest, PaletteDef, RecordEntry, RecordTable, ShopDef, SpriteAnimDef,
    TechDef,
};
use serde::de::DeserializeOwned;

use crate::diagnostics::{Diagnostic, ValidationReport, suggest_closest};
use crate::script::{
    ScriptHandlerKind, SpannedHandlerTarget, SpannedScriptOp, parse_spanned_with_diagnostics,
};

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
    pub(super) root: PathBuf,
    pub(super) manifest_path: PathBuf,
    pub(super) manifest_text: String,
    pub(super) manifest: PackManifest,
}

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

/// Validates an ordered list of content packs and collects all structural, syntax, and
/// cross-reference diagnostics without stopping at the first error.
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

    let mut packs: Vec<PackInput> = Vec::new();
    for root in dirs {
        let manifest_path = root.join("pack.json");
        let Some((manifest_text, manifest)) =
            read_json_diag::<PackManifest>(&manifest_path, &mut diags)
        else {
            continue;
        };

        if !is_safe_pack_id(&manifest.id) {
            diags.push(diag_at_json_key(
                "vfs.invalid_pack_id",
                format!(
                    "pack id '{}' must be non-empty and contain no path separators",
                    manifest.id
                ),
                &manifest_path,
                &manifest_text,
                "id",
                None,
            ));
        }

        if manifest.replaces_base {
            packs.clear();
        }

        let mounted_ids: Vec<&str> = packs.iter().map(|p| p.manifest.id.as_str()).collect();
        for dep in &manifest.dependencies {
            if !mounted_ids.contains(&dep.as_str()) {
                let help = suggest_closest(dep, mounted_ids.iter().copied())
                    .map(|m| format!("did you mean `{m}`?"));
                diags.push(diag_at_json_key(
                    "vfs.missing_dependency",
                    format!(
                        "pack '{}' depends on missing earlier pack '{dep}'",
                        manifest.id
                    ),
                    &manifest_path,
                    &manifest_text,
                    "dependencies",
                    help,
                ));
            }
        }

        packs.push(PackInput {
            root,
            manifest_path,
            manifest_text,
            manifest,
        });
    }

    let pack_ids: Vec<String> = packs.iter().map(|p| p.manifest.id.clone()).collect();
    if packs.is_empty() {
        return ValidationReport {
            pack_ids,
            diagnostics: diags,
        };
    }

    let characters: LoadedTable<CharacterDef> =
        load_record_table(&packs, "data/characters.json", &mut diags);
    let enemies: LoadedTable<EnemyDef> = load_record_table(&packs, "data/enemies.json", &mut diags);
    let enemy_ai: LoadedTable<EnemyAiDef> =
        load_record_table(&packs, "data/enemy_ai.json", &mut diags);
    let techs: LoadedTable<TechDef> = load_record_table(&packs, "data/techs.json", &mut diags);
    let items: LoadedTable<ItemDef> = load_record_table(&packs, "data/items.json", &mut diags);
    let shops: LoadedTable<ShopDef> = load_record_table(&packs, "data/shops.json", &mut diags);
    let eras: LoadedTable<EraDef> = load_record_table(&packs, "data/eras.json", &mut diags);
    let minigames: LoadedTable<MinigameDef> =
        load_record_table(&packs, "data/minigames.json", &mut diags);
    let endings: LoadedTable<EndingDef> =
        load_record_table(&packs, "data/endings.json", &mut diags);
    let flags: LoadedTable<FlagDef> = load_record_table(&packs, "data/flags.json", &mut diags);
    let dialogue = load_dialogue_dir(&packs, "data/dialogue", &mut diags);

    let maps = load_dir_records(
        &packs,
        "maps",
        "json",
        "map",
        |_| true,
        |m: &MapDef| m.id.clone(),
        &mut diags,
    );
    let palettes = load_dir_records(
        &packs,
        "assets/palettes",
        "json",
        "palette",
        |_| true,
        |p: &PaletteDef| p.id.clone(),
        &mut diags,
    );
    let _sprite_anims = load_dir_records(
        &packs,
        "assets/sprites",
        "json",
        "sprite animation",
        |stem| stem.ends_with(".anim"),
        |anim: &SpriteAnimDef| anim.id.clone(),
        &mut diags,
    );

    let scripts = load_scripts(&packs, &mut diags);

    validate_entry_points(&packs, &maps, &mut diags);
    validate_characters(&characters, &techs, &items, &mut diags);
    validate_techs(&techs, &characters, &mut diags);
    validate_enemies(&enemies, &enemy_ai, &items, &mut diags);
    validate_enemy_ai(&enemy_ai, &enemies, &techs, &mut diags);
    validate_shops(&shops, &items, &mut diags);
    validate_maps(&maps, &eras, &palettes, &scripts, &mut diags);
    validate_eras(&eras, &maps, &mut diags);
    validate_minigames_multi(&minigames, &items, &maps, &mut diags);
    validate_endings_multi(&endings, &characters, &flags, &mut diags);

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
        validate_script_ast(&ast, &db, bound, &mut diags);
    }

    ValidationReport {
        pack_ids,
        diagnostics: diags,
    }
}

fn is_safe_pack_id(id: &str) -> bool {
    if id.is_empty()
        || id.trim() != id
        || id.contains('/')
        || id.contains('\\')
        || id.contains('\0')
    {
        return false;
    }
    let mut comps = Path::new(id).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn read_json_diag<T: DeserializeOwned>(
    path: &Path,
    diags: &mut Vec<Diagnostic>,
) -> Option<(String, T)> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(err) => {
            diags.push(
                Diagnostic::error(
                    "vfs.io",
                    format!("failed to read {}: {err}", path.display()),
                )
                .with_file(path),
            );
            return None;
        }
    };
    match serde_json::from_str(&text) {
        Ok(parsed) => Some((text, parsed)),
        Err(err) => {
            let line = err.line().max(1);
            let col = err.column().max(1);
            let src_line = text.lines().nth(line - 1).map(str::to_string);
            diags.push(
                Diagnostic::error("vfs.json", format!("failed to parse JSON: {err}"))
                    .with_file(path)
                    .with_location(line, col, 1, src_line),
            );
            None
        }
    }
}

fn list_sorted_ext_files(
    dir: &Path,
    ext: &str,
    diags: &mut Vec<Diagnostic>,
) -> Option<Vec<PathBuf>> {
    if !dir.exists() {
        return Some(Vec::new());
    }
    let read_dir = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) => {
            diags.push(
                Diagnostic::error(
                    "vfs.io",
                    format!("failed to read directory {}: {err}", dir.display()),
                )
                .with_file(dir),
            );
            return None;
        }
    };
    let mut files = Vec::new();
    for entry in read_dir {
        match entry {
            Ok(e) => {
                let p = e.path();
                if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some(ext) {
                    files.push(p);
                }
            }
            Err(err) => {
                diags.push(
                    Diagnostic::error(
                        "vfs.io",
                        format!("failed to enumerate {}: {err}", dir.display()),
                    )
                    .with_file(dir),
                );
            }
        }
    }
    files.sort();
    Some(files)
}

fn apply_table_with_source<T>(
    target: &mut BTreeMap<String, SourcedRecord<T>>,
    table: RecordTable<T>,
    path: &Path,
    text: &str,
) {
    for (id, entry) in table.0 {
        match entry {
            RecordEntry::Delete { delete: true } => {
                target.remove(&id);
            }
            RecordEntry::Delete { delete: false } => {}
            RecordEntry::Value(value) => {
                target.insert(
                    id,
                    SourcedRecord {
                        value,
                        file: path.to_path_buf(),
                        text: text.to_string(),
                    },
                );
            }
        }
    }
}

fn load_record_table<T: DeserializeOwned>(
    packs: &[PackInput],
    rel_path: &str,
    diags: &mut Vec<Diagnostic>,
) -> LoadedTable<T> {
    let mut table = LoadedTable::default();
    for pack in packs {
        let path = pack.root.join(rel_path);
        if !path.exists() {
            continue;
        }
        let Some((text, parsed)) = read_json_diag::<RecordTable<T>>(&path, diags) else {
            table.ok = false;
            continue;
        };
        apply_table_with_source(&mut table.entries, parsed, &path, &text);
    }
    table
}

fn load_dialogue_dir(
    packs: &[PackInput],
    rel_dir: &str,
    diags: &mut Vec<Diagnostic>,
) -> LoadedTable<DialogueEntry> {
    let mut table = LoadedTable::default();
    for pack in packs {
        let dir = pack.root.join(rel_dir);
        let Some(files) = list_sorted_ext_files(&dir, "json", diags) else {
            table.ok = false;
            continue;
        };
        for path in files {
            let Some((text, parsed)) = read_json_diag::<RecordTable<DialogueEntry>>(&path, diags)
            else {
                table.ok = false;
                continue;
            };
            apply_table_with_source(&mut table.entries, parsed, &path, &text);
        }
    }
    table
}

fn collect_winning_pack_files<S>(
    packs: &[PackInput],
    rel_dir: &str,
    ext: &str,
    stem_filter: S,
    diags: &mut Vec<Diagnostic>,
) -> (BTreeMap<String, PathBuf>, bool)
where
    S: Fn(&str) -> bool,
{
    let mut winning = BTreeMap::new();
    let mut ok = true;
    for pack in packs {
        let dir = pack.root.join(rel_dir);
        let Some(files) = list_sorted_ext_files(&dir, ext, diags) else {
            ok = false;
            continue;
        };
        for path in files {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                && stem_filter(stem)
            {
                winning.insert(stem.to_string(), path);
            }
        }
    }
    (winning, ok)
}

fn load_dir_records<T, S, F>(
    packs: &[PackInput],
    rel_dir: &str,
    ext: &str,
    id_label: &str,
    stem_filter: S,
    key_fn: F,
    diags: &mut Vec<Diagnostic>,
) -> LoadedTable<T>
where
    T: DeserializeOwned,
    S: Fn(&str) -> bool,
    F: Fn(&T) -> String,
{
    let (winning, mut ok) = collect_winning_pack_files(packs, rel_dir, ext, stem_filter, diags);
    let mut table = LoadedTable::default();
    for path in winning.into_values() {
        let Some((text, value)) = read_json_diag::<T>(&path, diags) else {
            ok = false;
            continue;
        };
        let id = key_fn(&value);
        if let Some(prev) = table.entries.get(&id) {
            diags.push(diag_at_json_key(
                "vfs.duplicate_id",
                format!(
                    "duplicate {id_label} id '{id}' also defined in '{}'",
                    prev.file.display()
                ),
                &path,
                &text,
                "id",
                None,
            ));
            continue;
        }
        table.entries.insert(
            id,
            SourcedRecord {
                value,
                file: path,
                text,
            },
        );
    }
    table.ok = ok;
    table
}

fn load_scripts(
    packs: &[PackInput],
    diags: &mut Vec<Diagnostic>,
) -> BTreeMap<String, ParsedScriptFile> {
    let (paths, _) = collect_winning_pack_files(packs, "scripts", "script", |_| true, diags);

    let mut scripts = BTreeMap::new();
    for (stem, path) in paths {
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
