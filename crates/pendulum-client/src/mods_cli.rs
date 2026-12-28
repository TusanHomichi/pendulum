//! Unified `pendulum mods` CLI subcommands (`inspect`, `validate`, `scaffold`)
//! powered by [`kit_ui::cli`] and Pendulum's full domain validator.

use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::{Subcommand, ValueEnum};
use kit_pack::ScanPath;
use kit_pack::catalog::PackCatalog;
use kit_pack::loader::LoadOptions;
use kit_pack::manifest::{PackId, PackKind};
use kit_pack::resolver::{ModEntry, PlanStatus, ResolvedPlan};
use kit_pack::saves::{SaveScope, save_plan};
use kit_ui::cli::{
    IgnoredPackSummary, InvalidPackSummary, ModInspectReport, ModPackSummary, ModValidateReport,
    ScaffoldOptions as KitScaffoldOptions, scaffold_mod_dir,
};
use pendulum_core::{
    DiagnosticSeverity, PRESENTATION, pendulum_host_capabilities, schema_mappings, validate_packs,
};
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
    /// Inspect discovered packs using the unified reborn-kit catalog + Pendulum validator.
    Inspect {
        /// Directory scanned for packs (defaults to `packs` when no `--pack` dirs are given).
        #[arg(long)]
        packs_dir: Option<PathBuf>,
        /// Explicit pack directories to include in order.
        #[arg(long = "pack")]
        extra_packs: Vec<PathBuf>,
        /// Optional root or total-conversion pack ID to select.
        #[arg(long)]
        root: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Validate discovered packs using the unified reborn-kit + Pendulum validator.
    Validate {
        /// Directory scanned for packs (defaults to `packs` when no `--pack` dirs are given).
        #[arg(long)]
        packs_dir: Option<PathBuf>,
        /// Explicit pack directories to include in order.
        #[arg(long = "pack")]
        extra_packs: Vec<PathBuf>,
        /// Optional root or total-conversion pack ID to select.
        #[arg(long)]
        root: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Scaffold a clean starter mod directory with `mod.json` and schema mappings.
    Scaffold {
        /// Destination directory (must not already exist).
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

impl ModsCommand {
    /// Whether this subcommand requested machine-readable `--json` output on stdout.
    #[must_use]
    pub const fn is_json(&self) -> bool {
        match self {
            Self::Inspect { json, .. } | Self::Validate { json, .. } => *json,
            Self::Scaffold { .. } => false,
        }
    }
}

fn open_catalog(
    packs_dir: Option<PathBuf>,
    extra_packs: Vec<PathBuf>,
) -> Result<(PackCatalog<PendulumExt>, bool), String> {
    if packs_dir.is_none() && !extra_packs.is_empty() {
        return PackCatalog::<PendulumExt>::open_dirs(&extra_packs)
            .map(|catalog| (catalog, true))
            .map_err(|(dir, err)| format!("failed to open pack '{}': {err}", dir.display()));
    }
    let dir = packs_dir.unwrap_or_else(|| PathBuf::from("packs"));
    let mut places = Vec::with_capacity(1 + extra_packs.len());
    places.push(ScanPath::Folder(dir));
    for pack in extra_packs {
        places.push(ScanPath::Pack(pack));
    }
    Ok((PackCatalog::<PendulumExt>::scan(&places, &[]), false))
}

fn resolve_catalog_plan(
    catalog: &PackCatalog<PendulumExt>,
    explicit_pack_list: bool,
    requested_root: Option<&PackId>,
) -> Result<ResolvedPlan, String> {
    if let Some(root_id) = requested_root {
        let Some(found) = catalog
            .found()
            .iter()
            .find(|fp| &fp.pack.manifest.id == root_id)
        else {
            return Err(format!(
                "requested --root `{root_id}` was not found in the opened pack catalog"
            ));
        };
        let is_tc = found.pack.manifest.kind == PackKind::TotalConversion;
        let is_root = matches!(found.pack.manifest.kind, PackKind::Base | PackKind::Sandbox);
        if !is_tc && !is_root {
            return Err(format!(
                "requested --root `{root_id}` has kind `{}` and cannot be selected as a root or total conversion",
                found.pack.manifest.kind.as_str()
            ));
        }
        let mut entries = Vec::new();
        if is_tc {
            entries.push(ModEntry {
                id: root_id.clone(),
                enabled: true,
            });
        }
        if explicit_pack_list {
            for fp in catalog.found() {
                if fp.pack.manifest.kind == PackKind::Overlay {
                    entries.push(ModEntry {
                        id: fp.pack.manifest.id.clone(),
                        enabled: true,
                    });
                }
            }
        }
        let selected_root = if is_root { Some(root_id) } else { None };
        return Ok(catalog.plan(&[], selected_root, &entries));
    }

    if explicit_pack_list {
        Ok(catalog.plan_in_order(&[]))
    } else {
        Ok(catalog.plan(&[], None, &[]))
    }
}

fn pendulum_load_options() -> LoadOptions {
    LoadOptions {
        host_caps: pendulum_host_capabilities(),
        ..LoadOptions::default()
    }
}

fn collect_pendulum_domain_errors(
    catalog: &PackCatalog<PendulumExt>,
    plan: &ResolvedPlan,
) -> Vec<String> {
    let Some(order) = catalog.packs_for_plan(plan) else {
        return Vec::new();
    };
    let pack_dirs: Vec<PathBuf> = order
        .iter()
        .filter_map(|p| p.path().map(PathBuf::from))
        .collect();
    if pack_dirs.len() != order.len() {
        return Vec::new();
    }
    let report = validate_packs(&pack_dirs);
    report
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == DiagnosticSeverity::Error)
        .map(|d| d.to_string())
        .collect()
}

fn render_kit_errors(report: &kit_pack::report::Report) -> Vec<String> {
    report.errors.iter().map(ToString::to_string).collect()
}

fn build_inspect_report(
    catalog: &mut PackCatalog<PendulumExt>,
    explicit_pack_list: bool,
    requested_root: Result<Option<PackId>, String>,
) -> ModInspectReport {
    let invalid: Vec<InvalidPackSummary> = catalog
        .invalid()
        .iter()
        .map(|inv| InvalidPackSummary {
            label: inv.source.clone(),
            id: inv.id.as_ref().map(|id| id.as_str().to_owned()),
            error: inv.error.to_string(),
        })
        .collect();
    let ignored: Vec<IgnoredPackSummary> = catalog
        .ignored()
        .iter()
        .map(|ign| IgnoredPackSummary {
            label: ign.label.clone(),
            reason: format!("{:?}", ign.reason),
        })
        .collect();
    let incomplete_scan = catalog.incomplete().is_some();

    let plan = match requested_root
        .and_then(|root| resolve_catalog_plan(catalog, explicit_pack_list, root.as_ref()))
    {
        Ok(plan) => plan,
        Err(err) => {
            let packs = catalog
                .found()
                .iter()
                .map(|fp| ModPackSummary {
                    id: fp.pack.manifest.id.as_str().to_owned(),
                    name: fp.pack.manifest.name.clone(),
                    version: fp.pack.manifest.version.to_string(),
                    kind: fp.pack.manifest.kind.as_str().to_owned(),
                    path: fp.path.as_ref().map(|p| p.display().to_string()),
                    active: false,
                })
                .collect();
            return ModInspectReport {
                ready: false,
                plan_summary: err.clone(),
                load_order: Vec::new(),
                save_scope: None,
                stack_fingerprint: None,
                stack_fingerprint_error: None,
                incomplete_scan,
                packs,
                invalid,
                ignored,
                mount_errors: vec![err],
            };
        }
    };

    let plan_summary = plan.describe_plan();
    let mut ready = plan.status == PlanStatus::Ready;
    let load_order: Vec<String> = plan
        .load_order
        .iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    let active_set: BTreeSet<&str> = plan.load_order.iter().map(PackId::as_str).collect();
    let packs = catalog
        .found()
        .iter()
        .map(|fp| ModPackSummary {
            id: fp.pack.manifest.id.as_str().to_owned(),
            name: fp.pack.manifest.name.clone(),
            version: fp.pack.manifest.version.to_string(),
            kind: fp.pack.manifest.kind.as_str().to_owned(),
            path: fp.path.as_ref().map(|p| p.display().to_string()),
            active: active_set.contains(fp.pack.manifest.id.as_str()),
        })
        .collect();

    let mut save_scope = None;
    let mut stack_fingerprint = None;
    let mut stack_fingerprint_error = None;
    let mut mount_errors = Vec::new();

    if ready {
        let spec = pendulum_schema::spec::content_spec();
        let options = pendulum_load_options();
        match catalog.load_plan(&spec, &plan, &options) {
            Ok(content) => {
                let sp = save_plan(&content, &PRESENTATION);
                save_scope = Some(match sp.scope {
                    SaveScope::Vanilla => "vanilla".to_owned(),
                    SaveScope::Profile { slug } => format!("profile:{slug}"),
                });
                match content.stack_fingerprint() {
                    Ok(fp) => stack_fingerprint = Some(fp.sha256),
                    Err(err) => stack_fingerprint_error = Some(err.to_string()),
                }
                let domain_errs = collect_pendulum_domain_errors(catalog, &plan);
                if !domain_errs.is_empty() {
                    ready = false;
                    mount_errors.extend(domain_errs);
                }
            }
            Err(report) => {
                ready = false;
                mount_errors.extend(render_kit_errors(&report));
            }
        }
    }

    ModInspectReport {
        ready,
        plan_summary,
        load_order,
        save_scope,
        stack_fingerprint,
        stack_fingerprint_error,
        incomplete_scan,
        packs,
        invalid,
        ignored,
        mount_errors,
    }
}

fn build_validate_report(
    catalog: &mut PackCatalog<PendulumExt>,
    explicit_pack_list: bool,
    requested_root: Result<Option<PackId>, String>,
) -> ModValidateReport {
    let plan = match requested_root
        .and_then(|root| resolve_catalog_plan(catalog, explicit_pack_list, root.as_ref()))
    {
        Ok(plan) => plan,
        Err(err) => {
            return ModValidateReport {
                ok: false,
                plan_summary: err.clone(),
                load_order: Vec::new(),
                errors: vec![err],
            };
        }
    };

    let plan_summary = plan.describe_plan();
    let load_order: Vec<String> = plan
        .load_order
        .iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    let mut errors: Vec<String> = catalog
        .invalid()
        .iter()
        .map(|inv| format!("{}: {}", inv.source, inv.error))
        .collect();
    if let Some(inc) = catalog.incomplete() {
        errors.push(format!("incomplete catalog scan: {inc:?}"));
    }

    if plan.status != PlanStatus::Ready {
        errors.push(plan_summary.clone());
    } else {
        let spec = pendulum_schema::spec::content_spec();
        let options = pendulum_load_options();
        match catalog.check_plan(&spec, &plan, &options) {
            Ok(_) => {
                errors.extend(collect_pendulum_domain_errors(catalog, &plan));
            }
            Err(report) => {
                errors.extend(render_kit_errors(&report));
            }
        }
    }

    ModValidateReport {
        ok: plan.status == PlanStatus::Ready && errors.is_empty(),
        plan_summary,
        load_order,
        errors,
    }
}

/// Executes a `pendulum mods <subcommand>` action, returning formatted stdout on
/// success or formatted error output on failure. When `--json` is set, both
/// `Ok` and `Err` contain a single valid JSON report document.
pub fn run_mods_command(action: ModsCommand) -> Result<String, String> {
    match action {
        ModsCommand::Inspect {
            packs_dir,
            extra_packs,
            root,
            json,
        } => {
            let parsed_root = root
                .as_deref()
                .map(PackId::new)
                .transpose()
                .map_err(|err| format!("invalid --root pack id: {err}"));
            let report = match open_catalog(packs_dir, extra_packs) {
                Ok((mut catalog, explicit_pack_list)) => {
                    build_inspect_report(&mut catalog, explicit_pack_list, parsed_root)
                }
                Err(err) => ModInspectReport {
                    ready: false,
                    plan_summary: err.clone(),
                    load_order: Vec::new(),
                    save_scope: None,
                    stack_fingerprint: None,
                    stack_fingerprint_error: None,
                    incomplete_scan: false,
                    packs: Vec::new(),
                    invalid: Vec::new(),
                    ignored: Vec::new(),
                    mount_errors: vec![err],
                },
            };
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
            let parsed_root = root
                .as_deref()
                .map(PackId::new)
                .transpose()
                .map_err(|err| format!("invalid --root pack id: {err}"));
            let report = match open_catalog(packs_dir, extra_packs) {
                Ok((mut catalog, explicit_pack_list)) => {
                    build_validate_report(&mut catalog, explicit_pack_list, parsed_root)
                }
                Err(err) => ModValidateReport {
                    ok: false,
                    plan_summary: err.clone(),
                    load_order: Vec::new(),
                    errors: vec![err],
                },
            };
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
                    schema_mappings()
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

    use serde_json::json;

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

    fn template_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/template")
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
            packs_dir: Some(root.clone()),
            extra_packs: vec![sandbox_dir()],
            root: Some("sandbox".to_owned()),
            json: true,
        })
        .expect("validate catalog");
        let v: serde_json::Value = serde_json::from_str(&validate_json).expect("valid json");
        assert_eq!(v["ok"], true);
        assert_eq!(v["load_order"], json!(["sandbox", "sample_overlay"]));

        let inspect_json = run_mods_command(ModsCommand::Inspect {
            packs_dir: Some(root.clone()),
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

    #[test]
    fn mods_cli_root_selection_tc_activation_missing_root_and_explicit_order() {
        // 1. sandbox + template with `--root template` enables the total conversion.
        let tc_with_sandbox = run_mods_command(ModsCommand::Validate {
            packs_dir: None,
            extra_packs: vec![sandbox_dir(), template_dir()],
            root: Some("template".to_owned()),
            json: true,
        })
        .expect("template TC with sandbox present must succeed");
        let v1: serde_json::Value = serde_json::from_str(&tc_with_sandbox).unwrap();
        assert_eq!(v1["ok"], true);
        assert_eq!(v1["load_order"], json!(["template"]));

        // 2. Standalone template with `--root template` succeeds.
        let standalone_tc = run_mods_command(ModsCommand::Inspect {
            packs_dir: None,
            extra_packs: vec![template_dir()],
            root: Some("template".to_owned()),
            json: true,
        })
        .expect("standalone template with --root template must succeed");
        let v2: serde_json::Value = serde_json::from_str(&standalone_tc).unwrap();
        assert_eq!(v2["ready"], true);
        assert_eq!(v2["load_order"], json!(["template"]));

        // 3. Missing `--root no_such_root` MUST fail with valid JSON, never fall back to sandbox!
        let missing_err = run_mods_command(ModsCommand::Validate {
            packs_dir: None,
            extra_packs: vec![sandbox_dir()],
            root: Some("no_such_root".to_owned()),
            json: true,
        })
        .expect_err("missing --root must fail");
        let v3: serde_json::Value = serde_json::from_str(&missing_err).expect("valid json on err");
        assert_eq!(v3["ok"], false);
        assert!(
            v3["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e.as_str().unwrap_or("").contains("no_such_root")),
            "expected missing root error, got {v3}"
        );

        // 4. Out-of-order explicit overlays MUST be rejected (explicit order preserved).
        let dir = temp_dir("order");
        let mod_a = dir.join("mod_a");
        let mod_b = dir.join("mod_b");
        fs::create_dir_all(&mod_a).unwrap();
        fs::create_dir_all(&mod_b).unwrap();
        fs::write(
            mod_a.join("mod.json"),
            json!({
                "schema_version": 1,
                "id": "mod_a",
                "name": "Mod A",
                "version": "0.1.0",
                "kind": "overlay",
                "requires": { "sandbox": "*" }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            mod_b.join("mod.json"),
            json!({
                "schema_version": 1,
                "id": "mod_b",
                "name": "Mod B",
                "version": "0.1.0",
                "kind": "overlay",
                "requires": { "sandbox": "*", "mod_a": "*" }
            })
            .to_string(),
        )
        .unwrap();

        let bad_order = run_mods_command(ModsCommand::Validate {
            packs_dir: None,
            extra_packs: vec![sandbox_dir(), mod_b.clone(), mod_a.clone()],
            root: None,
            json: true,
        })
        .expect_err("out-of-order explicit packs must fail");
        let v4: serde_json::Value = serde_json::from_str(&bad_order).expect("valid json");
        assert_eq!(v4["ok"], false);

        // 5. Pendulum domain validation failure (invalid kit-expr formula) surfaces in mods validate!
        let bad_rules = dir.join("bad_rules");
        fs::create_dir_all(bad_rules.join("patches/rules")).unwrap();
        fs::write(
            bad_rules.join("mod.json"),
            json!({
                "schema_version": 1,
                "id": "bad_rules",
                "name": "Bad Rules",
                "version": "0.1.0",
                "kind": "overlay",
                "requires": { "sandbox": "*" }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            bad_rules.join("patches/rules/broken.json"),
            json!({
                "formulas": {
                    "battle.physical_damage": "power + ???"
                }
            })
            .to_string(),
        )
        .unwrap();

        let domain_err = run_mods_command(ModsCommand::Validate {
            packs_dir: None,
            extra_packs: vec![sandbox_dir(), bad_rules],
            root: None,
            json: true,
        })
        .expect_err("broken kit-expr formula must fail mods validate");
        let v5: serde_json::Value = serde_json::from_str(&domain_err).expect("valid json");
        assert_eq!(v5["ok"], false);
        assert!(
            !v5["errors"].as_array().unwrap().is_empty(),
            "expected Pendulum domain error in report: {v5}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
