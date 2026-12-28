//! Unified `pendulum mods` CLI subcommands (`inspect`, `validate`, `scaffold`)
//! powered by [`kit_ui::cli`].

use std::path::PathBuf;

use clap::{Subcommand, ValueEnum};
use kit_pack::ScanPath;
use kit_pack::catalog::PackCatalog;
use kit_pack::loader::LoadOptions;
use kit_pack::manifest::{PackId, PackKind};
use kit_ui::cli::{
    ScaffoldOptions as KitScaffoldOptions, inspect_catalog, scaffold_mod_dir, validate_catalog,
};
use pendulum_core::PRESENTATION;
use pendulum_schema::PendulumExt;

/// Starter pack kind accepted by `pendulum mods scaffold`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ScaffoldPackKind {
    Overlay,
    TotalConversion,
}

impl From<ScaffoldPackKind> for PackKind {
    fn from(value: ScaffoldPackKind) -> Self {
        match value {
            ScaffoldPackKind::Overlay => Self::Overlay,
            ScaffoldPackKind::TotalConversion => Self::TotalConversion,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum ModsCommand {
    /// Inspect discovered packs using the unified reborn-kit mod catalog report.
    Inspect {
        /// Directory scanned for packs [default: packs].
        #[arg(long, default_value = "packs")]
        packs_dir: PathBuf,
        /// Additional pack directories to include.
        #[arg(long = "pack")]
        extra_packs: Vec<PathBuf>,
        /// Optional root pack ID to select.
        #[arg(long)]
        root: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Validate discovered packs using the unified reborn-kit catalog validator.
    Validate {
        /// Directory scanned for packs [default: packs].
        #[arg(long, default_value = "packs")]
        packs_dir: PathBuf,
        /// Additional pack directories to include.
        #[arg(long = "pack")]
        extra_packs: Vec<PathBuf>,
        /// Optional root pack ID to select.
        #[arg(long)]
        root: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Scaffold a clean starter mod directory with `mod.json` and schema mappings.
    Scaffold {
        /// Destination directory (must not exist or must be empty).
        dir: PathBuf,
        /// Stable lowercase pack identifier.
        #[arg(long)]
        id: String,
        /// Human-readable pack title.
        #[arg(long)]
        name: String,
        /// Pack kind (`overlay` or `total-conversion`).
        #[arg(long, value_enum, default_value_t = ScaffoldPackKind::Overlay)]
        kind: ScaffoldPackKind,
        /// Required root pack ID for overlays (e.g. `sandbox` or `base`).
        #[arg(long)]
        base_id: Option<String>,
        /// Optional SemVer requirement for `--base-id` (defaults to `*`).
        #[arg(long)]
        base_version: Option<String>,
        /// Optional relative path to `schemas/` for `.vscode/settings.json`.
        #[arg(long)]
        schemas_path: Option<String>,
    },
}

fn build_schema_mappings() -> Vec<(String, String)> {
    let mut documents: Vec<(&str, String)> = pendulum_schema::spec::TABLES
        .iter()
        .map(|(doc, file)| (*doc, format!("/{file}")))
        .collect();
    let (dialogue, dialogue_dir) = pendulum_schema::spec::DIALOGUE;
    documents.push((dialogue, format!("/{dialogue_dir}/*.json")));
    for (doc, dir) in pendulum_schema::spec::FAMILIES {
        documents.push((doc, format!("/{dir}/*.json")));
    }
    let mut mappings = Vec::with_capacity(documents.len() * 2);
    for (doc, pattern) in &documents {
        let stem = pendulum_schema::schema_stem(doc);
        mappings.push((format!("{stem}.schema.json"), pattern.clone()));
        mappings.push((
            format!("{stem}.patch.schema.json"),
            format!("/{}{pattern}", kit_pack::content::PATCHES_DIR),
        ));
    }
    mappings
}

fn scan_catalog(packs_dir: PathBuf, extra_packs: Vec<PathBuf>) -> PackCatalog<PendulumExt> {
    let mut places = Vec::with_capacity(1 + extra_packs.len());
    places.push(ScanPath::Folder(packs_dir));
    for dir in extra_packs {
        places.push(ScanPath::Pack(dir));
    }
    PackCatalog::<PendulumExt>::scan(&places, &[])
}

/// Executes a `pendulum mods <subcommand>` action, returning formatted stdout on
/// success or formatted error output on failure.
pub fn run_mods_command(action: ModsCommand) -> Result<String, String> {
    match action {
        ModsCommand::Inspect {
            packs_dir,
            extra_packs,
            root,
            json,
        } => {
            let selected_root = root
                .as_deref()
                .map(PackId::new)
                .transpose()
                .map_err(|err| format!("invalid --root pack id: {err}"))?;
            let mut catalog = scan_catalog(packs_dir, extra_packs);
            let spec = pendulum_schema::spec::content_spec();
            let report = inspect_catalog(
                &mut catalog,
                &spec,
                &PRESENTATION,
                &[],
                selected_root.as_ref(),
                &[],
                &LoadOptions::default(),
            );
            let rendered = if json {
                serde_json::to_string_pretty(&report)
                    .map_err(|err| format!("failed to serialize inspect report: {err}"))?
            } else {
                report.format_human()
            };
            if report.ready && report.mount_errors.is_empty() {
                Ok(rendered)
            } else {
                Err(rendered)
            }
        }
        ModsCommand::Validate {
            packs_dir,
            extra_packs,
            root,
            json,
        } => {
            let selected_root = root
                .as_deref()
                .map(PackId::new)
                .transpose()
                .map_err(|err| format!("invalid --root pack id: {err}"))?;
            let mut catalog = scan_catalog(packs_dir, extra_packs);
            let spec = pendulum_schema::spec::content_spec();
            let report = validate_catalog(
                &mut catalog,
                &spec,
                &[],
                selected_root.as_ref(),
                &[],
                &LoadOptions::default(),
            );
            let rendered = if json {
                serde_json::to_string_pretty(&report)
                    .map_err(|err| format!("failed to serialize validate report: {err}"))?
            } else {
                report.format_human()
            };
            if report.ok {
                Ok(rendered)
            } else {
                Err(rendered)
            }
        }
        ModsCommand::Scaffold {
            dir,
            id,
            name,
            kind,
            base_id,
            base_version,
            schemas_path,
        } => {
            let pack_id = PackId::new(&id).map_err(|err| format!("invalid --id `{id}`: {err}"))?;
            let base_pack_id = match (kind, base_id) {
                (ScaffoldPackKind::Overlay, Some(raw)) => Some(
                    PackId::new(&raw).map_err(|err| format!("invalid --base-id `{raw}`: {err}"))?,
                ),
                (ScaffoldPackKind::Overlay, None) => Some(PackId::new("sandbox").expect("valid")),
                (ScaffoldPackKind::TotalConversion, _) => None,
            };
            let opts = KitScaffoldOptions {
                id: pack_id,
                name,
                game_namespace: Some("pendulum".to_owned()),
                base_id: base_pack_id,
                base_version_req: base_version,
                kind: kind.into(),
                schemas_rel_path: schemas_path.clone(),
                schema_mappings: if schemas_path.is_some() {
                    build_schema_mappings()
                } else {
                    Vec::new()
                },
            };
            let written = scaffold_mod_dir(&dir, &opts).map_err(|err| err.to_string())?;
            Ok(format!(
                "Scaffolded mod '{id}' in '{}' ({} file(s)).",
                dir.display(),
                written.len()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "pendulum-mods-cli-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    fn sandbox_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox")
    }

    #[test]
    fn unified_mods_cli_scaffolds_validates_and_inspects_overlay_catalog() {
        let root = temp_dir("e2e");
        let mod_dir = root.join("sample_overlay");
        let scaffold_msg = run_mods_command(ModsCommand::Scaffold {
            dir: mod_dir.clone(),
            id: "sample_overlay".to_owned(),
            name: "Sample Overlay".to_owned(),
            kind: ScaffoldPackKind::Overlay,
            base_id: Some("sandbox".to_owned()),
            base_version: None,
            schemas_path: Some("../../schemas".to_owned()),
        })
        .expect("scaffold overlay");
        assert!(scaffold_msg.contains("sample_overlay"));
        assert!(mod_dir.join("mod.json").exists());
        assert!(mod_dir.join(".vscode/settings.json").exists());

        let validate_json = run_mods_command(ModsCommand::Validate {
            packs_dir: root.clone(),
            extra_packs: vec![sandbox_dir()],
            root: Some("sandbox".to_owned()),
            json: true,
        })
        .expect("validate catalog");
        let v: serde_json::Value = serde_json::from_str(&validate_json).expect("valid json");
        assert_eq!(v["ok"], true);
        assert_eq!(
            v["load_order"],
            serde_json::json!(["sandbox", "sample_overlay"])
        );

        let inspect_json = run_mods_command(ModsCommand::Inspect {
            packs_dir: root.clone(),
            extra_packs: vec![sandbox_dir()],
            root: Some("sandbox".to_owned()),
            json: true,
        })
        .expect("inspect catalog");
        let i: serde_json::Value = serde_json::from_str(&inspect_json).expect("valid json");
        assert_eq!(i["ready"], true);
        assert!(i["stack_fingerprint"].is_string());

        let _ = fs::remove_dir_all(&root);
    }
}
