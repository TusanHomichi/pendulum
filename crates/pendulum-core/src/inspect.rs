//! Composed pack-stack inspector for mod authoring and load-order debugging.
//!
//! Reuses [`validate_and_mount`] and [`ContentStack::save_plan`] so the
//! reported load order, save-slot isolation, provenance, and validation counts
//! always match what the game boots.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use kit_pack::FileRole;
use kit_pack::loader::StackFingerprint;
use kit_pack::manifest::PackKind;
use kit_pack::saves::{SaveCause, SaveScope};
use serde::Serialize;

use crate::diagnostics::{ValidationReport, serialize_path_lossy};
use crate::validate::validate_and_mount;
use crate::vfs::{ContentStack, GameDatabase};

/// Structured summary of a mounted pack stack, its resolved layers, save-slot
/// isolation policy, effective database counts, and overlay provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackStackInspection {
    pub packs: Vec<LayerInspection>,
    pub stack_fingerprint: Option<StackFingerprint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_fingerprint_error: Option<String>,
    pub entry_map: Option<String>,
    pub entry_spawn: Option<String>,
    pub save_isolation: SaveIsolationSummary,
    pub counts: Option<DatabaseCounts>,
    pub total_assets: usize,
    pub validation_errors: usize,
    pub validation_warnings: usize,
}

/// Metadata and file provenance for one mounted pack layer in load order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LayerInspection {
    pub layer: usize,
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: String,
    #[serde(serialize_with = "serialize_path_lossy")]
    pub root: PathBuf,
    pub authors: Vec<String>,
    pub patched_documents: Vec<String>,
    pub added_documents: Vec<String>,
    pub added_assets: Vec<String>,
    pub asset_overrides: Vec<String>,
    pub extra_files: Vec<String>,
}

/// Explains where saves for this pack stack live and which packs caused profile isolation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SaveIsolationSummary {
    pub scope: String,
    #[serde(serialize_with = "serialize_path_lossy")]
    pub save_dir: PathBuf,
    pub art_only_packs: Vec<String>,
    pub content_affecting_packs: Vec<SaveAffectingPack>,
}

/// One pack in the stack that moves saves into an isolated profile, with its reasons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SaveAffectingPack {
    pub pack_id: String,
    pub causes: Vec<String>,
}

/// Effective composed record counts across every game table and document family.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DatabaseCounts {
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
    pub dialogue: usize,
    pub maps: usize,
    pub scripts: usize,
    pub palettes: usize,
    pub sprite_anims: usize,
}

impl DatabaseCounts {
    fn from_db(db: &GameDatabase) -> Self {
        Self {
            characters: db.characters.len(),
            enemies: db.enemies.len(),
            enemy_ai: db.enemy_ai.len(),
            techs: db.techs.len(),
            items: db.items.len(),
            shops: db.shops.len(),
            eras: db.eras.len(),
            minigames: db.minigames.len(),
            endings: db.endings.len(),
            flags: db.flags.len(),
            dialogue: db.dialogue.len(),
            maps: db.maps.len(),
            scripts: db.scripts.len(),
            palettes: db.palettes.len(),
            sprite_anims: db.sprite_anims.len(),
        }
    }
}

/// Mounts and inspects an ordered list of content pack directories.
///
/// Returns `Err(report)` when the pack engine cannot compose the stack at all
/// (for example missing `mod.json`, invalid load order, or unordered conflicts).
/// When the stack composes, returns the full inspection alongside the
/// [`ValidationReport`] (which may still contain Pendulum cross-reference errors
/// or warnings).
pub fn inspect_packs<I, P>(
    pack_dirs: I,
) -> Result<(PackStackInspection, ValidationReport), ValidationReport>
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    let (report, mounted) = validate_and_mount(pack_dirs);
    let Some(mounted) = mounted else {
        return Err(report);
    };
    let (stack, db_res) = mounted.into_stack_and_database();
    let inspection = build_inspection(&stack, db_res.ok().as_ref(), &report);
    Ok((inspection, report))
}

fn build_inspection(
    stack: &ContentStack,
    db: Option<&GameDatabase>,
    report: &ValidationReport,
) -> PackStackInspection {
    let mut seen_assets: BTreeSet<String> = BTreeSet::new();
    let packs: Vec<LayerInspection> = stack
        .packs()
        .iter()
        .enumerate()
        .map(|(layer, mounted)| {
            let mut patched_documents = Vec::new();
            let mut added_documents = Vec::new();
            let mut added_assets = Vec::new();
            let mut asset_overrides = Vec::new();
            let mut extra_files = Vec::new();
            if let Some(pack_files) = stack.content().packs.get(layer) {
                for file in &pack_files.files {
                    match file.role {
                        FileRole::Patch => patched_documents.push(file.target.as_str().to_string()),
                        FileRole::Added => added_documents.push(file.target.as_str().to_string()),
                        FileRole::Asset => {
                            let target = file.target.as_str().to_string();
                            if layer > 0 {
                                if seen_assets.contains(&target) {
                                    asset_overrides.push(target.clone());
                                } else {
                                    added_assets.push(target.clone());
                                }
                            }
                            seen_assets.insert(target);
                        }
                        FileRole::Extra => extra_files.push(file.target.as_str().to_string()),
                        _ => {}
                    }
                }
            }
            patched_documents.sort();
            added_documents.sort();
            added_assets.sort();
            asset_overrides.sort();
            extra_files.sort();
            LayerInspection {
                layer,
                id: mounted.manifest.id.to_string(),
                name: mounted.manifest.name.clone(),
                version: mounted.manifest.version.to_string(),
                kind: format_pack_kind(mounted.manifest.kind).to_string(),
                root: mounted.root.clone(),
                authors: mounted.manifest.authors.clone(),
                patched_documents,
                added_documents,
                added_assets,
                asset_overrides,
                extra_files,
            }
        })
        .collect();

    let plan = stack.save_plan();
    let scope = match &plan.scope {
        SaveScope::Vanilla => "vanilla".to_string(),
        SaveScope::Profile { slug } => format!("profile:{slug}"),
    };
    let save_dir = stack.save_dir(Path::new("saves"));
    let art_only_packs = plan.art_only.iter().map(ToString::to_string).collect();
    let content_affecting_packs = plan
        .affecting
        .iter()
        .map(|(pack_id, causes)| SaveAffectingPack {
            pack_id: pack_id.to_string(),
            causes: causes.iter().map(format_save_cause).collect(),
        })
        .collect();

    let (stack_fingerprint, stack_fingerprint_error) = match stack.stack_fingerprint() {
        Ok(fp) => (Some(fp), None),
        Err(err) => (None, Some(err.to_string())),
    };

    PackStackInspection {
        packs,
        stack_fingerprint,
        stack_fingerprint_error,
        entry_map: db.map(|d| d.entry_map.clone()),
        entry_spawn: db.and_then(|d| d.entry_spawn.clone()),
        save_isolation: SaveIsolationSummary {
            scope,
            save_dir,
            art_only_packs,
            content_affecting_packs,
        },
        counts: db.map(DatabaseCounts::from_db),
        total_assets: stack.content().assets.len(),
        validation_errors: report.error_count(),
        validation_warnings: report.warning_count(),
    }
}

fn format_pack_kind(kind: PackKind) -> &'static str {
    match kind {
        PackKind::Base => "base",
        PackKind::Sandbox => "sandbox",
        PackKind::TotalConversion => "total_conversion",
        PackKind::Overlay => "overlay",
    }
}

fn format_save_cause(cause: &SaveCause) -> String {
    match cause {
        SaveCause::Root { kind } => format!("root:{}", format_pack_kind(*kind)),
        SaveCause::Patch { target } => format!("patch:{}", target.as_str()),
        SaveCause::Added { target } => format!("added:{}", target.as_str()),
        SaveCause::Extra { path } => format!("extra:{}", path.as_str()),
        SaveCause::Asset { target } => format!("asset:{}", target.as_str()),
        _ => "content_change".to_string(),
    }
}

impl PackStackInspection {
    /// Renders a concise human-readable report of the mounted stack and overlay provenance.
    pub fn format_human(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Mounted pack stack ({} layer(s)):", self.packs.len());
        for layer in &self.packs {
            let _ = writeln!(
                out,
                "  [{}] {} v{} ({}) — {} [{}]",
                layer.layer,
                layer.id,
                layer.version,
                layer.kind,
                layer.name,
                layer.root.display()
            );
            if !layer.patched_documents.is_empty() {
                let _ = writeln!(out, "      patches: {}", layer.patched_documents.join(", "));
            }
            if !layer.added_documents.is_empty() {
                let _ = writeln!(out, "      added:   {}", layer.added_documents.join(", "));
            }
            if !layer.added_assets.is_empty() {
                let _ = writeln!(out, "      +assets: {}", layer.added_assets.join(", "));
            }
            if !layer.asset_overrides.is_empty() {
                let _ = writeln!(out, "      ~assets: {}", layer.asset_overrides.join(", "));
            }
            if !layer.extra_files.is_empty() {
                let _ = writeln!(out, "      extras:  {}", layer.extra_files.join(", "));
            }
        }
        if let Some(fp) = &self.stack_fingerprint {
            let _ = writeln!(out, "Stack fingerprint: {}", fp.sha256);
        } else if let Some(err) = &self.stack_fingerprint_error {
            let _ = writeln!(out, "Stack fingerprint: unavailable ({err})");
        }
        if let Some(entry_map) = &self.entry_map {
            let spawn = self.entry_spawn.as_deref().unwrap_or("<default>");
            let _ = writeln!(out, "Entry point: {entry_map} @ {spawn}");
        }
        let _ = writeln!(
            out,
            "Save isolation: {} -> {}",
            self.save_isolation.scope,
            self.save_isolation.save_dir.display()
        );
        if !self.save_isolation.art_only_packs.is_empty() {
            let _ = writeln!(
                out,
                "  presentation-only overlays: {}",
                self.save_isolation.art_only_packs.join(", ")
            );
        }
        for affecting in &self.save_isolation.content_affecting_packs {
            let _ = writeln!(
                out,
                "  isolated by '{}': {}",
                affecting.pack_id,
                affecting.causes.join(", ")
            );
        }
        if let Some(c) = &self.counts {
            let _ = writeln!(
                out,
                "Composed database: {} maps, {} scripts, {} dialogue, {} chars, {} enemies ({} AI), {} techs, {} items, {} shops, {} eras, {} minigames, {} endings, {} flags, {} palettes, {} sprite_anims, {} assets",
                c.maps,
                c.scripts,
                c.dialogue,
                c.characters,
                c.enemies,
                c.enemy_ai,
                c.techs,
                c.items,
                c.shops,
                c.eras,
                c.minigames,
                c.endings,
                c.flags,
                c.palettes,
                c.sprite_anims,
                self.total_assets,
            );
        }
        let _ = write!(
            out,
            "Validation: {} error(s), {} warning(s)",
            self.validation_errors, self.validation_warnings
        );
        out
    }

    /// Formats this inspection report as pretty JSON for editor tooling and CI scripts.
    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect("PackStackInspection serialization cannot fail")
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::scaffold::{ScaffoldOptions, scaffold_pack};

    #[test]
    fn inspect_sandbox_and_layered_overlay_reports_provenance_and_save_scope() {
        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let (base_info, base_report) =
            inspect_packs([&sandbox]).expect("inspect sandbox pack cleanly");
        assert_eq!(base_report.error_count(), 0);
        assert_eq!(base_info.packs.len(), 1);
        assert_eq!(base_info.packs[0].id, "sandbox");
        assert_eq!(base_info.packs[0].kind, "sandbox");
        assert_eq!(base_info.entry_map.as_deref(), Some("clockwork_square"));
        assert_eq!(base_info.save_isolation.scope, "profile:sandbox");
        assert!(base_info.counts.as_ref().is_some_and(|c| c.maps >= 2));

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let addon_dir = std::env::temp_dir().join(format!(
            "pendulum-inspect-addon-{}-{nanos}",
            std::process::id()
        ));
        scaffold_pack(
            &addon_dir,
            &ScaffoldOptions {
                id: "inspect_addon".to_string(),
                name: "Inspect Addon".to_string(),
                author: "Tester".to_string(),
                total_conversion: false,
                dependency: Some("sandbox".to_string()),
                schemas_rel_path: None,
            },
        )
        .expect("scaffold overlay addon");

        let (layered, report) =
            inspect_packs([&sandbox, &addon_dir]).expect("inspect sandbox + overlay");
        let _ = fs::remove_dir_all(&addon_dir);

        assert_eq!(report.error_count(), 0);
        assert_eq!(layered.packs.len(), 2);
        assert_eq!(layered.packs[1].id, "inspect_addon");
        assert!(
            layered.packs[1]
                .patched_documents
                .iter()
                .any(|p| p == "data/items.json"),
            "overlay patch provenance should list data/items.json: {:?}",
            layered.packs[1].patched_documents
        );
        let human = layered.format_human();
        assert!(human.contains("Mounted pack stack (2 layer(s)):"));
        assert!(human.contains("patches:") && human.contains("data/items.json"));
        let json: serde_json::Value =
            serde_json::from_str(&layered.to_json_pretty()).expect("parse inspection json");
        assert_eq!(json["packs"][1]["id"], "inspect_addon");
        assert_eq!(json["validation_errors"], 0);
    }

    #[test]
    fn inspect_separates_added_assets_from_asset_overrides() {
        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let addon_dir = std::env::temp_dir().join(format!(
            "pendulum-inspect-assets-{}-{nanos}",
            std::process::id()
        ));
        scaffold_pack(
            &addon_dir,
            &ScaffoldOptions {
                id: "asset_split_addon".to_string(),
                name: "Asset Split Addon".to_string(),
                author: "Tester".to_string(),
                total_conversion: false,
                dependency: Some("sandbox".to_string()),
                schemas_rel_path: None,
            },
        )
        .expect("scaffold overlay addon");
        // Override an existing sandbox asset (`audio/sfx/cursor.wav`) and add a brand-new asset.
        let sfx_dir = addon_dir.join("assets/audio/sfx");
        fs::create_dir_all(&sfx_dir).expect("create assets/audio/sfx");
        fs::copy(
            sandbox.join("audio/sfx/cursor.wav"),
            sfx_dir.join("cursor.wav"),
        )
        .expect("copy cursor override");
        fs::copy(
            sandbox.join("audio/sfx/cursor.wav"),
            sfx_dir.join("brand_new_chime.wav"),
        )
        .expect("copy brand new asset");

        let (layered, _report) =
            inspect_packs([&sandbox, &addon_dir]).expect("inspect sandbox + asset overlay");
        let _ = fs::remove_dir_all(&addon_dir);

        let overlay = &layered.packs[1];
        assert!(
            overlay
                .asset_overrides
                .iter()
                .any(|a| a == "audio/sfx/cursor.wav"),
            "expected audio/sfx/cursor.wav in asset_overrides: {overlay:?}"
        );
        assert!(
            !overlay
                .added_assets
                .iter()
                .any(|a| a == "audio/sfx/cursor.wav"),
            "overridden asset must not appear in added_assets: {overlay:?}"
        );
        assert!(
            overlay
                .added_assets
                .iter()
                .any(|a| a == "audio/sfx/brand_new_chime.wav"),
            "expected audio/sfx/brand_new_chime.wav in added_assets: {overlay:?}"
        );
        assert!(
            !overlay
                .asset_overrides
                .iter()
                .any(|a| a == "audio/sfx/brand_new_chime.wav"),
            "new asset must not appear in asset_overrides: {overlay:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn inspection_to_json_pretty_handles_non_utf8_unix_paths_without_panicking() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let weird = PathBuf::from(OsString::from_vec(vec![b'p', b'a', 0xFF, b'k']));
        let inspection = PackStackInspection {
            packs: vec![LayerInspection {
                layer: 0,
                id: "sandbox".to_string(),
                name: "Sandbox".to_string(),
                version: "0.1.0".to_string(),
                kind: "sandbox".to_string(),
                root: weird.clone(),
                authors: Vec::new(),
                patched_documents: Vec::new(),
                added_documents: Vec::new(),
                added_assets: Vec::new(),
                asset_overrides: Vec::new(),
                extra_files: Vec::new(),
            }],
            stack_fingerprint: None,
            stack_fingerprint_error: None,
            entry_map: None,
            entry_spawn: None,
            save_isolation: SaveIsolationSummary {
                scope: "vanilla".to_string(),
                save_dir: weird,
                art_only_packs: Vec::new(),
                content_affecting_packs: Vec::new(),
            },
            counts: None,
            total_assets: 0,
            validation_errors: 0,
            validation_warnings: 0,
        };
        let parsed: serde_json::Value =
            serde_json::from_str(&inspection.to_json_pretty()).expect("valid json");
        assert!(parsed["packs"][0]["root"].as_str().is_some());
        assert!(parsed["save_isolation"]["save_dir"].as_str().is_some());
    }

    #[test]
    fn inspect_reports_deterministic_stack_fingerprint_in_human_and_json_output() {
        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let (first, _) = inspect_packs([&sandbox]).expect("first sandbox inspection");
        let (second, _) = inspect_packs([&sandbox]).expect("second sandbox inspection");

        let fp_first = first
            .stack_fingerprint
            .as_ref()
            .expect("sandbox stack fingerprint");
        let fp_second = second
            .stack_fingerprint
            .as_ref()
            .expect("second sandbox stack fingerprint");
        assert_eq!(fp_first, fp_second);
        assert_eq!(fp_first.sha256.len(), 64);
        assert_eq!(fp_first.packs.len(), 1);
        assert_eq!(fp_first.packs[0].id.as_str(), "sandbox");
        assert!(
            first
                .format_human()
                .contains(&format!("Stack fingerprint: {}", fp_first.sha256)),
            "{}",
            first.format_human()
        );

        let json: serde_json::Value =
            serde_json::from_str(&first.to_json_pretty()).expect("parse inspection json");
        assert_eq!(json["stack_fingerprint"]["sha256"], fp_first.sha256);
        assert_eq!(json["stack_fingerprint"]["packs"][0]["id"], "sandbox");
        assert!(json.get("stack_fingerprint_error").is_none());

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let addon_dir = std::env::temp_dir().join(format!(
            "pendulum-inspect-fp-{}-{nanos}",
            std::process::id()
        ));
        scaffold_pack(
            &addon_dir,
            &ScaffoldOptions {
                id: "fp_addon".to_string(),
                name: "Fingerprint Addon".to_string(),
                author: "Tester".to_string(),
                total_conversion: false,
                dependency: Some("sandbox".to_string()),
                schemas_rel_path: None,
            },
        )
        .expect("scaffold overlay addon");

        let (layered, _) = inspect_packs([&sandbox, &addon_dir]).expect("layered inspection");
        let _ = fs::remove_dir_all(&addon_dir);

        let fp_layered = layered
            .stack_fingerprint
            .as_ref()
            .expect("layered stack fingerprint");
        assert_eq!(fp_layered.packs.len(), 2);
        assert_eq!(fp_layered.packs[1].id.as_str(), "fp_addon");
        assert_ne!(fp_layered.sha256, fp_first.sha256);
    }

    fn copy_tree(from: &Path, to: &Path) {
        fs::create_dir_all(to).expect("create dir");
        for entry in fs::read_dir(from).expect("read dir") {
            let entry = entry.expect("dir entry");
            let dest = to.join(entry.file_name());
            if entry.file_type().expect("file type").is_dir() {
                copy_tree(&entry.path(), &dest);
            } else {
                fs::copy(entry.path(), dest).expect("copy file");
            }
        }
    }

    #[test]
    fn inspect_reports_fingerprint_error_when_asset_disappears_after_mount() {
        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let temp_pack = std::env::temp_dir().join(format!(
            "pendulum-inspect-missing-asset-{}-{nanos}",
            std::process::id()
        ));
        copy_tree(&sandbox, &temp_pack);

        let (report, mounted) = validate_and_mount([&temp_pack]);
        let mounted = mounted.expect("mounted sandbox copy");
        let (stack, db_res) = mounted.into_stack_and_database();
        let db = db_res.expect("valid sandbox database");

        // Remove an uncached asset after mount so stack_fingerprint fails while
        // the rest of the inspection still succeeds cleanly.
        let removed_asset = temp_pack.join("audio/sfx/cursor.wav");
        fs::remove_file(&removed_asset).expect("remove mounted asset");

        let inspection = build_inspection(&stack, Some(&db), &report);
        let _ = fs::remove_dir_all(&temp_pack);

        assert!(inspection.stack_fingerprint.is_none());
        let err = inspection
            .stack_fingerprint_error
            .as_deref()
            .expect("stack_fingerprint_error should be populated");
        assert!(err.contains("cursor.wav"), "unexpected error: {err}");

        let human = inspection.format_human();
        assert!(
            human.contains(&format!("Stack fingerprint: unavailable ({err})")),
            "{human}"
        );

        let json: serde_json::Value =
            serde_json::from_str(&inspection.to_json_pretty()).expect("parse inspection json");
        assert!(json["stack_fingerprint"].is_null());
        assert_eq!(json["stack_fingerprint_error"], err);
        assert_eq!(json["packs"][0]["id"], "sandbox");
        assert_eq!(json["validation_errors"], 0);
    }

    #[cfg(unix)]
    #[test]
    fn inspect_and_discovery_reject_unix_fifo_assets_without_hanging() {
        use std::process::Command;
        use std::sync::mpsc;
        use std::time::Duration;

        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos();
            let root = TempDirGuard(std::env::temp_dir().join(format!(
                "pendulum-inspect-fifo-{}-{nanos}",
                std::process::id()
            )));
            fs::create_dir_all(&root.0).expect("create temp root");

            // 1. A pack containing a Unix FIFO asset is rejected promptly by
            //    `inspect_packs` and `PackSet::scan` without blocking.
            let packs_dir = root.0.join("packs");
            let fifo_pack = packs_dir.join("sandbox_fifo");
            copy_tree(&sandbox, &fifo_pack);
            let fifo_asset = fifo_pack.join("audio/sfx/pipe.wav");
            let status = Command::new("mkfifo")
                .arg(&fifo_asset)
                .status()
                .expect("spawn mkfifo for pack discovery test");
            assert!(status.success(), "mkfifo must succeed");

            let report = inspect_packs([&fifo_pack]).expect_err("FIFO pack must be rejected");
            assert!(
                report.diagnostics.iter().any(|d| {
                    d.code == "vfs.io"
                        && d.file.as_deref() == Some(fifo_asset.as_path())
                        && d.message.contains("non-regular files are not allowed")
                        && d.message.contains("pipe.wav")
                }),
                "unexpected diagnostics for FIFO pack: {:?}",
                report.diagnostics
            );

            let scanned = crate::vfs::PackSet::scan(&packs_dir, &[]);
            assert!(scanned.found().is_empty(), "{scanned:?}");
            assert_eq!(scanned.invalid().len(), 1, "{scanned:?}");
            assert!(
                scanned.incomplete().is_none(),
                "non-regular FIFO is a deterministic validation failure, not unreadable I/O: {:?}",
                scanned.incomplete()
            );
            assert!(
                scanned.invalid()[0]
                    .error
                    .to_string()
                    .contains("non-regular files are not allowed"),
                "{:?}",
                scanned.invalid()[0]
            );

            // 2. Swapping a mounted asset for a Unix FIFO after mounting fails
            //    fingerprinting cleanly (`stack_fingerprint_error`) without blocking.
            let swapped_pack = root.0.join("sandbox_swapped");
            copy_tree(&sandbox, &swapped_pack);
            let (report, mounted) = validate_and_mount([&swapped_pack]);
            let mounted = mounted.expect("mount clean sandbox copy");
            let (stack, db_res) = mounted.into_stack_and_database();
            let db = db_res.expect("valid sandbox database");

            let target_asset = swapped_pack.join("audio/sfx/cursor.wav");
            fs::remove_file(&target_asset).expect("remove original asset");
            let status = Command::new("mkfifo")
                .arg(&target_asset)
                .status()
                .expect("spawn mkfifo for post-mount swap test");
            assert!(status.success(), "mkfifo swap must succeed");

            let inspection = build_inspection(&stack, Some(&db), &report);
            assert!(inspection.stack_fingerprint.is_none());
            let err = inspection
                .stack_fingerprint_error
                .as_deref()
                .expect("stack_fingerprint_error must be set for FIFO asset");
            assert!(
                err.contains("cursor.wav") && err.contains("non-regular files are not allowed"),
                "unexpected fingerprint error: {err}"
            );
            let human = inspection.format_human();
            assert!(
                human.contains(&format!("Stack fingerprint: unavailable ({err})")),
                "{human}"
            );
            let json: serde_json::Value =
                serde_json::from_str(&inspection.to_json_pretty()).expect("parse inspection json");
            assert!(json["stack_fingerprint"].is_null());
            assert_eq!(json["stack_fingerprint_error"], err);

            let _ = tx.send(());
        });

        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(()) => handle
                .join()
                .expect("FIFO regression test worker thread panicked"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Err(payload) = handle.join() {
                    std::panic::resume_unwind(payload);
                }
                panic!("FIFO regression test worker exited without signaling completion");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("FIFO regression test timed out; blocked on Unix FIFO");
            }
        }
    }
}
