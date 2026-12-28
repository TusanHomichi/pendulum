//! Unified `pendulum mods` CLI subcommands (`inspect`, `validate`, `scaffold`)
//! powered by [`kit_ui::cli`], Pendulum's bounded `PackSource`, and full
//! Pendulum domain validation (including warnings).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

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
    BoundedPlanError, DiagnosticSeverity, PRESENTATION, load_bounded_plan,
    pendulum_host_capabilities, schema_mappings, validate_and_mount,
};
use pendulum_schema::PendulumExt;
use serde::Serialize;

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
        /// Root pack ID for overlays (defaults to `sandbox`).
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

/// Pendulum-extended inspect report preserving every [`ModInspectReport`] field
/// plus non-fatal warnings (such as shader override fallbacks).
#[derive(Debug, Clone, Serialize)]
struct PendulumInspectReport {
    #[serde(flatten)]
    base: ModInspectReport,
    warnings: Vec<String>,
}

impl PendulumInspectReport {
    fn format_human(&self) -> String {
        let mut out = self.base.format_human();
        if !self.warnings.is_empty() {
            out.push_str(&format!("Warnings ({}):\n", self.warnings.len()));
            for w in &self.warnings {
                out.push_str(&format!("  - {w}\n"));
            }
        }
        out
    }
}

/// Pendulum-extended validation report preserving every [`ModValidateReport`]
/// field plus non-fatal warnings (such as shader override fallbacks).
#[derive(Debug, Clone, Serialize)]
struct PendulumValidateReport {
    #[serde(flatten)]
    base: ModValidateReport,
    warnings: Vec<String>,
}

impl PendulumValidateReport {
    fn format_human(&self) -> String {
        let mut out = self.base.format_human();
        for w in &self.warnings {
            out.push_str(&format!("  warning: {w}\n"));
        }
        out
    }
}

struct OpenedCatalog {
    catalog: PackCatalog<PendulumExt>,
    explicit_only: bool,
    explicit_pack_ids: Vec<PackId>,
}

fn open_catalog(
    packs_dir: Option<PathBuf>,
    extra_packs: Vec<PathBuf>,
) -> Result<OpenedCatalog, String> {
    if packs_dir.is_none() && !extra_packs.is_empty() {
        let catalog = PackCatalog::<PendulumExt>::open_dirs(&extra_packs)
            .map_err(|(dir, err)| format!("failed to open pack '{}': {err}", dir.display()))?;
        let explicit_pack_ids = catalog
            .found()
            .iter()
            .map(|fp| fp.pack.manifest.id.clone())
            .collect();
        return Ok(OpenedCatalog {
            catalog,
            explicit_only: true,
            explicit_pack_ids,
        });
    }
    // Validate every explicit `--pack` path up front so missing, unreadable,
    // or invalid explicit paths fail fatally even when combined with `--packs-dir`.
    let explicit_pack_ids = if !extra_packs.is_empty() {
        let explicit_catalog =
            PackCatalog::<PendulumExt>::open_dirs(&extra_packs).map_err(|(dir, err)| {
                format!("failed to open explicit --pack '{}': {err}", dir.display())
            })?;
        explicit_catalog
            .found()
            .iter()
            .map(|fp| fp.pack.manifest.id.clone())
            .collect()
    } else {
        Vec::new()
    };
    let dir = packs_dir.unwrap_or_else(|| PathBuf::from("packs"));
    let mut places = Vec::with_capacity(1 + extra_packs.len());
    places.push(ScanPath::Folder(dir));
    for pack in extra_packs {
        places.push(ScanPath::Pack(pack));
    }
    let catalog = PackCatalog::<PendulumExt>::scan(&places, &[]);
    Ok(OpenedCatalog {
        catalog,
        explicit_only: false,
        explicit_pack_ids,
    })
}

fn resolve_catalog_plan(
    opened: &OpenedCatalog,
    requested_root: Option<&PackId>,
) -> Result<ResolvedPlan, String> {
    let catalog = &opened.catalog;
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
        if opened.explicit_only {
            for id in &opened.explicit_pack_ids {
                if catalog
                    .get(id)
                    .is_some_and(|fp| fp.pack.manifest.kind == PackKind::Overlay)
                {
                    entries.push(ModEntry {
                        id: id.clone(),
                        enabled: true,
                    });
                }
            }
        } else {
            for id in &opened.explicit_pack_ids {
                if id != root_id
                    && catalog
                        .get(id)
                        .is_some_and(|fp| fp.pack.manifest.kind == PackKind::Overlay)
                {
                    entries.push(ModEntry {
                        id: id.clone(),
                        enabled: true,
                    });
                }
            }
        }
        let selected_root = if is_root { Some(root_id) } else { None };
        return Ok(catalog.plan(&[], selected_root, &entries));
    }

    if opened.explicit_only {
        return Ok(catalog.plan_in_order(&[]));
    }

    if !opened.explicit_pack_ids.is_empty() {
        let mut selectable_roots: Vec<&PackId> = Vec::new();
        let mut entries = Vec::new();
        for id in &opened.explicit_pack_ids {
            let Some(fp) = catalog.get(id) else {
                return Err(format!(
                    "explicit --pack `{id}` is missing or duplicated in the opened pack catalog"
                ));
            };
            match fp.pack.manifest.kind {
                PackKind::Base | PackKind::Sandbox => {
                    selectable_roots.push(id);
                }
                PackKind::TotalConversion | PackKind::Overlay => {
                    entries.push(ModEntry {
                        id: id.clone(),
                        enabled: true,
                    });
                }
            }
        }
        if selectable_roots.len() > 1 {
            let ids: Vec<&str> = selectable_roots.iter().map(|id| id.as_str()).collect();
            return Err(format!(
                "multiple conflicting selectable roots supplied via --pack ({}); pass --root <id> or remove one root",
                ids.join(", ")
            ));
        }
        let first_selectable_root = selectable_roots.first().copied();
        return Ok(catalog.plan(&[], first_selectable_root, &entries));
    }

    Ok(catalog.plan(&[], None, &[]))
}

fn pendulum_load_options() -> LoadOptions {
    LoadOptions {
        host_caps: pendulum_host_capabilities(),
        ..LoadOptions::default()
    }
}

fn collect_pendulum_domain_diagnostics(
    catalog: &PackCatalog<PendulumExt>,
    plan: &ResolvedPlan,
) -> (Vec<String>, Vec<String>) {
    let Some(order) = catalog.packs_for_plan(plan) else {
        return (Vec::new(), Vec::new());
    };
    let pack_dirs: Vec<PathBuf> = order
        .iter()
        .filter_map(|p| p.path().map(PathBuf::from))
        .collect();
    if pack_dirs.len() != order.len() {
        return (Vec::new(), Vec::new());
    }
    let (report, mounted) = validate_and_mount(&pack_dirs);
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    for diag in report.diagnostics {
        match diag.severity {
            DiagnosticSeverity::Error => errors.push(diag.to_string()),
            DiagnosticSeverity::Warning => warnings.push(diag.to_string()),
        }
    }
    // Also run client-level Naga WGSL parse + semantic + pipeline-interface
    // validation so semantic shader errors surface in `mods validate`/`inspect`.
    if let Some(mounted) = mounted {
        let (shaders, _) =
            crate::presentation::build_shader_overrides_with_diagnostics(mounted.stack());
        for diag in shaders.diagnostics() {
            let reasons: Vec<String> = diag.errors.iter().map(ToString::to_string).collect();
            let entry = format!(
                "warning[vfs.shader]: shader override `{}` from pack `{}` fell back to built-in shader (Naga/WGSL): {}",
                diag.slot_id,
                diag.owner,
                reasons.join("; ")
            );
            let already_reported = warnings.iter().any(|w| {
                w.contains(&format!("`{}`", diag.slot_id))
                    && w.contains(&format!("`{}`", diag.owner))
            });
            if !already_reported {
                warnings.push(entry);
            }
        }
    }
    (errors, warnings)
}

fn render_bounded_plan_errors(err: BoundedPlanError) -> Vec<String> {
    match err {
        BoundedPlanError::InvalidPlan { stale_ready } => vec![if stale_ready {
            "resolved load-order plan is stale or incompatible with the opened pack catalog"
                .to_owned()
        } else {
            "load-order plan is not ready".to_owned()
        }],
        BoundedPlanError::Reopen { dir, error } => {
            vec![format!("failed to open pack '{}': {error}", dir.display())]
        }
        BoundedPlanError::Report(report) => report.errors.iter().map(ToString::to_string).collect(),
    }
}

fn build_inspect_report(
    opened: &mut OpenedCatalog,
    requested_root: Result<Option<PackId>, String>,
) -> PendulumInspectReport {
    let invalid: Vec<InvalidPackSummary> = opened
        .catalog
        .invalid()
        .iter()
        .map(|inv| InvalidPackSummary {
            label: inv.source.clone(),
            id: inv.id.as_ref().map(|id| id.as_str().to_owned()),
            error: inv.error.to_string(),
        })
        .collect();
    let ignored: Vec<IgnoredPackSummary> = opened
        .catalog
        .ignored()
        .iter()
        .map(|ign| IgnoredPackSummary {
            label: ign.label.clone(),
            reason: format!("{:?}", ign.reason),
        })
        .collect();
    let incomplete_scan = opened.catalog.incomplete().is_some();

    let plan = match requested_root.and_then(|root| resolve_catalog_plan(opened, root.as_ref())) {
        Ok(plan) => plan,
        Err(err) => {
            let packs = opened
                .catalog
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
            return PendulumInspectReport {
                base: ModInspectReport {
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
                },
                warnings: Vec::new(),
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
    let packs = opened
        .catalog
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
    let mut warnings = Vec::new();

    if ready {
        let spec = pendulum_schema::spec::content_spec();
        let options = pendulum_load_options();
        match load_bounded_plan(&mut opened.catalog, &spec, &plan, &options, false) {
            Ok((content, _, _)) => {
                let sp = save_plan(&content, &PRESENTATION);
                save_scope = Some(match sp.scope {
                    SaveScope::Vanilla => "vanilla".to_owned(),
                    SaveScope::Profile { slug } => format!("profile:{slug}"),
                });
                match content.stack_fingerprint() {
                    Ok(fp) => stack_fingerprint = Some(fp.sha256),
                    Err(err) => stack_fingerprint_error = Some(err.to_string()),
                }
                let (domain_errs, domain_warns) =
                    collect_pendulum_domain_diagnostics(&opened.catalog, &plan);
                warnings.extend(domain_warns);
                if !domain_errs.is_empty() {
                    ready = false;
                    mount_errors.extend(domain_errs);
                }
            }
            Err(err) => {
                ready = false;
                mount_errors.extend(render_bounded_plan_errors(err));
            }
        }
    }

    PendulumInspectReport {
        base: ModInspectReport {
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
        },
        warnings,
    }
}

fn build_validate_report(
    opened: &mut OpenedCatalog,
    requested_root: Result<Option<PackId>, String>,
) -> PendulumValidateReport {
    let plan = match requested_root.and_then(|root| resolve_catalog_plan(opened, root.as_ref())) {
        Ok(plan) => plan,
        Err(err) => {
            return PendulumValidateReport {
                base: ModValidateReport {
                    ok: false,
                    plan_summary: err.clone(),
                    load_order: Vec::new(),
                    errors: vec![err],
                },
                warnings: Vec::new(),
            };
        }
    };

    let plan_summary = plan.describe_plan();
    let load_order: Vec<String> = plan
        .load_order
        .iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    let mut errors: Vec<String> = opened
        .catalog
        .invalid()
        .iter()
        .map(|inv| format!("{}: {}", inv.source, inv.error))
        .collect();
    let mut warnings = Vec::new();
    if let Some(inc) = opened.catalog.incomplete() {
        errors.push(format!("incomplete catalog scan: {inc:?}"));
    }

    if plan.status != PlanStatus::Ready {
        errors.push(plan_summary.clone());
    } else {
        let spec = pendulum_schema::spec::content_spec();
        let options = pendulum_load_options();
        match load_bounded_plan(&mut opened.catalog, &spec, &plan, &options, true) {
            Ok(_) => {
                let (domain_errs, domain_warns) =
                    collect_pendulum_domain_diagnostics(&opened.catalog, &plan);
                errors.extend(domain_errs);
                warnings.extend(domain_warns);
            }
            Err(err) => {
                errors.extend(render_bounded_plan_errors(err));
            }
        }
    }

    PendulumValidateReport {
        base: ModValidateReport {
            ok: plan.status == PlanStatus::Ready && errors.is_empty(),
            plan_summary,
            load_order,
            errors,
        },
        warnings,
    }
}

/// Writes a minimal valid starter entry map + `game.pendulum.entry_map` into a
/// newly scaffolded Total Conversion so `pendulum mods validate` succeeds
/// immediately out of the box.
fn add_tc_starter_map(dir: &Path, name: &str) -> Result<usize, String> {
    let manifest_path = dir.join("mod.json");
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|err| format!("failed to read scaffolded mod.json: {err}"))?;
    let mut manifest: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|err| format!("failed to parse scaffolded mod.json: {err}"))?;
    manifest["game"]["pendulum"]["entry_map"] = serde_json::json!("opening_room");
    let mut updated = serde_json::to_string_pretty(&manifest)
        .map_err(|err| format!("failed to serialize updated mod.json: {err}"))?;
    updated.push('\n');
    fs::write(&manifest_path, updated)
        .map_err(|err| format!("failed to update scaffolded mod.json: {err}"))?;

    let maps_dir = dir.join("maps");
    fs::create_dir_all(&maps_dir)
        .map_err(|err| format!("failed to create starter maps directory: {err}"))?;
    let map_json = serde_json::json!({
        "id": "opening_room",
        "name": format!("{name} — Opening Room"),
        "width": 4,
        "height": 4,
        "layers": [],
        "collision": [
            true, true, true, true,
            true, false, false, true,
            true, false, false, true,
            true, true, true, true
        ],
        "spawns": [{
            "id": "start",
            "tile_x": 1,
            "tile_y": 1,
            "facing": "down"
        }]
    });
    let mut map_text = serde_json::to_string_pretty(&map_json)
        .map_err(|err| format!("failed to serialize starter map: {err}"))?;
    map_text.push('\n');
    fs::write(maps_dir.join("opening_room.json"), map_text)
        .map_err(|err| format!("failed to write starter map: {err}"))?;
    Ok(1)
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
                Ok(mut opened) => build_inspect_report(&mut opened, parsed_root),
                Err(err) => PendulumInspectReport {
                    base: ModInspectReport {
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
                    warnings: Vec::new(),
                },
            };
            let rendered = if json {
                serde_json::to_string_pretty(&report)
                    .map_err(|err| format!("failed to serialize inspect report: {err}"))?
            } else {
                report.format_human()
            };
            if report.base.ready && report.base.mount_errors.is_empty() {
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
                Ok(mut opened) => build_validate_report(&mut opened, parsed_root),
                Err(err) => PendulumValidateReport {
                    base: ModValidateReport {
                        ok: false,
                        plan_summary: err.clone(),
                        load_order: Vec::new(),
                        errors: vec![err],
                    },
                    warnings: Vec::new(),
                },
            };
            let rendered = if json {
                serde_json::to_string_pretty(&report)
                    .map_err(|err| format!("failed to serialize validate report: {err}"))?
            } else {
                report.format_human()
            };
            if report.base.ok {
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
                name: name.clone(),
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
            let mut written_count = scaffold_mod_dir(&dir, &opts)
                .map_err(|err| err.to_string())?
                .len();
            if kind == ScaffoldPackKind::TotalConversion {
                written_count += add_tc_starter_map(&dir, &name)?;
            }
            Ok(format!(
                "Scaffolded mod '{id}' in '{}' ({written_count} file(s)).",
                dir.display(),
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
    fn unified_mods_cli_scaffolds_validates_and_inspects_overlay_and_tc() {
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

        // Scaffolded Total Conversion validates cleanly out of the box!
        let tc_dir = root.join("starter_tc");
        run_mods_command(ModsCommand::Scaffold {
            dir: tc_dir.clone(),
            id: "starter_tc".to_owned(),
            name: "Starter TC".to_owned(),
            kind: ScaffoldPackKind::TotalConversion,
            base_id: None,
            base_version: None,
            schemas_path: None,
        })
        .expect("scaffold tc");
        let tc_validate = run_mods_command(ModsCommand::Validate {
            packs_dir: None,
            extra_packs: vec![tc_dir],
            root: None,
            json: true,
        })
        .expect("scaffolded TC must validate cleanly");
        let tc_v: serde_json::Value = serde_json::from_str(&tc_validate).unwrap();
        assert_eq!(tc_v["ok"], true);
        assert_eq!(tc_v["load_order"], json!(["starter_tc"]));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mods_cli_preserves_explicit_packs_with_empty_packs_dir_and_surfaces_shader_warnings() {
        let empty = temp_dir("empty-packs");
        fs::create_dir_all(&empty).unwrap();

        // Explicit packs with and without an empty `--packs-dir` must resolve identically (`["template"]`).
        let without_dir = run_mods_command(ModsCommand::Validate {
            packs_dir: None,
            extra_packs: vec![sandbox_dir(), template_dir()],
            root: None,
            json: true,
        })
        .expect("explicit sandbox+template");
        let with_empty_dir = run_mods_command(ModsCommand::Validate {
            packs_dir: Some(empty.clone()),
            extra_packs: vec![sandbox_dir(), template_dir()],
            root: None,
            json: true,
        })
        .expect("empty packs_dir + explicit sandbox+template");
        let v_a: serde_json::Value = serde_json::from_str(&without_dir).unwrap();
        let v_b: serde_json::Value = serde_json::from_str(&with_empty_dir).unwrap();
        assert_eq!(v_a["load_order"], json!(["template"]));
        assert_eq!(v_a["load_order"], v_b["load_order"]);

        // Invalid UTF-8 shader warning is surfaced in both `mods validate` and `mods inspect`!
        let bad_shader = empty.join("bad_shader_mod");
        fs::create_dir_all(bad_shader.join("assets/shaders")).unwrap();
        fs::write(
            bad_shader.join("mod.json"),
            json!({
                "schema_version": 1,
                "id": "bad_shader_mod",
                "name": "Bad Shader",
                "version": "0.1.0",
                "kind": "overlay",
                "requires": { "sandbox": "*" }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            bad_shader.join("assets/shaders/battle.effect.wgsl"),
            [0xFFu8, 0xFE, 0xFD],
        )
        .unwrap();

        let val_json = run_mods_command(ModsCommand::Validate {
            packs_dir: None,
            extra_packs: vec![sandbox_dir(), bad_shader.clone()],
            root: None,
            json: true,
        })
        .expect("shader fallback is a warning, not an error");
        let vv: serde_json::Value = serde_json::from_str(&val_json).unwrap();
        assert!(
            vv["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("vfs.shader")),
            "expected vfs.shader warning in mods validate report, got: {vv}"
        );

        let insp_json = run_mods_command(ModsCommand::Inspect {
            packs_dir: None,
            extra_packs: vec![sandbox_dir(), bad_shader],
            root: None,
            json: true,
        })
        .expect("inspect succeeds with shader warning");
        let iv: serde_json::Value = serde_json::from_str(&insp_json).unwrap();
        assert!(
            iv["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("vfs.shader")),
            "expected vfs.shader warning in mods inspect report, got: {iv}"
        );

        // Missing explicit `--pack` alongside `--packs-dir` MUST fail fatally with valid JSON!
        let missing_explicit = run_mods_command(ModsCommand::Inspect {
            packs_dir: Some(empty.clone()),
            extra_packs: vec![sandbox_dir(), empty.join("does_not_exist")],
            root: None,
            json: true,
        })
        .expect_err("missing explicit --pack must fail fatally");
        let mv: serde_json::Value =
            serde_json::from_str(&missing_explicit).expect("valid json on missing explicit pack");
        assert_eq!(mv["ready"], false);
        assert!(
            mv["mount_errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e.as_str().unwrap_or("").contains("does_not_exist")),
            "expected missing pack error in mount_errors, got: {mv}"
        );

        // Semantic WGSL type error (`return 123;`) surfaces in `mods validate --json` warnings via Naga!
        let sem_shader = empty.join("sem_shader_mod");
        fs::create_dir_all(sem_shader.join("assets/shaders")).unwrap();
        fs::write(
            sem_shader.join("mod.json"),
            json!({
                "schema_version": 1,
                "id": "sem_shader_mod",
                "name": "Semantic Shader Err",
                "version": "0.1.0",
                "kind": "overlay",
                "requires": { "sandbox": "*" }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            sem_shader.join("assets/shaders/battle.effect.wgsl"),
            "@fragment fn fs_main(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> { return 123; }",
        )
        .unwrap();
        let naga_val = run_mods_command(ModsCommand::Validate {
            packs_dir: None,
            extra_packs: vec![sandbox_dir(), sem_shader],
            root: None,
            json: true,
        })
        .expect("naga shader fallback surfaces as warning");
        let nv: serde_json::Value = serde_json::from_str(&naga_val).unwrap();
        assert!(
            nv["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("Naga/WGSL")),
            "expected Naga semantic warning in mods validate report, got: {nv}"
        );

        let _ = fs::remove_dir_all(&empty);
    }

    #[test]
    fn mods_cli_root_selection_tc_activation_missing_root_and_explicit_order() {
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
