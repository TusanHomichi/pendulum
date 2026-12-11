//! Opening pack folders and resolving their load order with the kit.
//!
//! Base and sandbox packs are roots: one of them is the default root (the
//! player's choice, else the first base pack, else the first sandbox).
//! Total conversions and overlays are the resolver's candidates, ordered by
//! the player's entries. The kit's resolver alone turns that into a load
//! order; nothing here sorts packs.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kit_diag::SourceMap;
use kit_pack::discovery::{DiscoveryEntry, OpenPack, discover_mods, open_pack};
use kit_pack::loader::{LoadOptions, check, load};
use kit_pack::manifest::{PackId, PackKind};
use kit_pack::report::{KitPackError, KitPackErrorKind, Report};
use kit_pack::resolver::{
    Adjustment, Candidate, MissingProblem, ModEntry, ModInfo, PlanError, PlanStatus, ResolveInput,
    ResolvedPlan, Strategy, resolve,
};
use kit_pack::source::DirectorySource;
use pendulum_schema::PendulumExt;
use pendulum_schema::spec::{DIALOGUE, FAMILIES, content_spec};

use super::{ContentError, ContentStack, MountedPack};

/// One opened pack folder.
#[derive(Debug)]
pub struct FoundPack {
    /// The folder.
    pub dir: PathBuf,
    /// Its validated `mod.json` and file source.
    pub pack: OpenPack<PendulumExt>,
}

impl FoundPack {
    /// Whether the pack is a root the resolver takes as its default root.
    pub fn is_default_root_kind(&self) -> bool {
        matches!(self.pack.manifest.kind, PackKind::Base | PackKind::Sandbox)
    }
}

/// Pack folders opened for one plan and mount.
#[derive(Debug)]
pub struct PackSet {
    found: Vec<FoundPack>,
    /// Folders with a `mod.json` (or legacy `pack.json`) that failed to open.
    invalid: Vec<(String, KitPackError)>,
    sources: SourceMap,
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn open_dir(dir: &Path, sources: &mut SourceMap) -> Result<FoundPack, KitPackError> {
    let pack = open_pack(Arc::new(DirectorySource::new(dir)), sources)?;
    Ok(FoundPack {
        dir: dir.to_path_buf(),
        pack,
    })
}

impl PackSet {
    /// Opens exactly these folders, in this order (a folder named twice is
    /// opened once). Every folder must hold a valid `mod.json`.
    pub fn open_dirs<I, P>(dirs: I) -> Result<Self, ContentError>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut sources = SourceMap::default();
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();
        for dir in dirs {
            let dir = dir.as_ref();
            if !seen.insert(canonical(dir)) {
                continue;
            }
            let pack = open_dir(dir, &mut sources).map_err(|error| ContentError::Open {
                dir: dir.to_path_buf(),
                error: Box::new(error),
            })?;
            found.push(pack);
        }
        Ok(Self {
            found,
            invalid: Vec::new(),
            sources,
        })
    }

    /// Opens `extra` folders (packs mounted from elsewhere, the base and
    /// sandbox folders) and every pack folder directly in `packs_dir`, each
    /// once. Folders with no descriptor are not packs; folders whose
    /// descriptor fails are kept as invalid candidates for the player to see.
    pub fn scan(packs_dir: &Path, extra: &[PathBuf]) -> Self {
        let mut sources = SourceMap::default();
        let mut found = Vec::new();
        let mut invalid = Vec::new();
        let mut seen = BTreeSet::new();
        for dir in extra {
            if !dir.is_dir() || !seen.insert(canonical(dir)) {
                continue;
            }
            match open_dir(dir, &mut sources) {
                Ok(pack) => found.push(pack),
                Err(error) => invalid.push((dir.display().to_string(), error)),
            }
        }
        // A missing `packs/` directory simply offers no mods; any unreadable or
        // non-directory path is recorded so the player sees why scanning failed.
        let entries = match discover_mods::<PendulumExt>(packs_dir, &[], &mut sources) {
            Ok(entries) => entries,
            Err(error) => {
                invalid.push((packs_dir.display().to_string(), error));
                Vec::new()
            }
        };
        for entry in entries {
            match entry {
                DiscoveryEntry::Pack(pack) => {
                    let dir = PathBuf::from(pack.source.label());
                    if seen.insert(canonical(&dir)) {
                        found.push(FoundPack { dir, pack });
                    }
                }
                DiscoveryEntry::Invalid { label, error } => {
                    if seen.insert(canonical(Path::new(&label))) {
                        invalid.push((label, error));
                    }
                }
                DiscoveryEntry::Ignored { .. } => {}
            }
        }
        Self {
            found,
            invalid,
            sources,
        }
    }

    /// Every opened pack, roots included.
    pub fn found(&self) -> &[FoundPack] {
        &self.found
    }

    /// Folders that failed to open, with why.
    pub fn invalid(&self) -> &[(String, KitPackError)] {
        &self.invalid
    }

    /// The opened pack with id `id`.
    pub fn get(&self, id: &PackId) -> Option<&FoundPack> {
        self.found.iter().find(|f| f.pack.manifest.id == *id)
    }

    /// The default root: `chosen` when it names a root here, else the first
    /// base pack, else the first sandbox pack.
    pub fn default_root(&self, chosen: Option<&PackId>) -> Option<&FoundPack> {
        let roots = || self.found.iter().filter(|f| f.is_default_root_kind());
        chosen
            .and_then(|id| roots().find(|f| f.pack.manifest.id == *id))
            .or_else(|| roots().find(|f| f.pack.manifest.kind == PackKind::Base))
            .or_else(|| roots().next())
    }

    /// The kit resolver's plan for the player's `entries` over this set,
    /// with `root` as the chosen default root.
    pub fn plan(&self, root: Option<&PackId>, entries: &[ModEntry]) -> ResolvedPlan {
        let default_root = self.default_root(root);
        self.resolve(default_root, entries, false)
    }

    /// The plan for folders given in order (`--pack`, tests): the first base
    /// or sandbox folder is the default root, and every other folder is an
    /// enabled entry in the order given (a second root is refused by the
    /// resolver).
    pub fn plan_in_order(&self) -> ResolvedPlan {
        let default_root = self.found.iter().find(|f| f.is_default_root_kind());
        let entries: Vec<ModEntry> = self
            .found
            .iter()
            .filter(|f| default_root.is_none_or(|r| !std::ptr::eq(r, *f)))
            .map(|f| ModEntry {
                id: f.pack.manifest.id.clone(),
                enabled: true,
            })
            .collect();
        self.resolve(default_root, &entries, true)
    }

    /// Resolves with `default_root`. Other base and sandbox packs are offered
    /// to the resolver (which refuses a second root) only when the player
    /// named them; a scanned packs folder holding several roots just offers
    /// a choice of root. A root sharing its id with another folder is always
    /// offered, so the resolver refuses the duplicate instead of one folder
    /// silently shadowing the other.
    fn resolve(
        &self,
        default_root: Option<&FoundPack>,
        entries: &[ModEntry],
        other_roots: bool,
    ) -> ResolvedPlan {
        let root_info = default_root.map(|r| ModInfo::of(&r.pack));
        let shares_id = |pack: &FoundPack| {
            self.found
                .iter()
                .filter(|f| f.pack.manifest.id == pack.pack.manifest.id)
                .count()
                > 1
        };
        let mut candidates: Vec<Candidate> = self
            .found
            .iter()
            .filter(|f| default_root.is_none_or(|r| !std::ptr::eq(r, *f)))
            .filter(|f| other_roots || !f.is_default_root_kind() || shares_id(f))
            .map(|f| Candidate::Valid(ModInfo::of(&f.pack)))
            .collect();
        candidates.extend(
            self.invalid
                .iter()
                .map(|(source, error)| Candidate::Invalid {
                    source: source.clone(),
                    error: error.clone(),
                }),
        );
        resolve(
            &ResolveInput {
                default_root: root_info.as_ref(),
                candidates: &candidates,
                entries,
            },
            Strategy::MinimalDisplacement,
        )
    }

    /// Loads a ready plan through the kit.
    pub fn mount(self, plan: &ResolvedPlan) -> Result<ContentStack, ContentError> {
        let Self { found, sources, .. } = self;
        let order = ordered(&found, plan)?;
        reject_nested_documents(&order)?;
        let packs: Vec<&OpenPack<PendulumExt>> = order.iter().map(|f| &f.pack).collect();
        let mut sources = sources;
        let content = load(
            &content_spec(),
            &packs,
            &LoadOptions::default(),
            &mut sources,
        )
        .map_err(|report| ContentError::pack(report, &sources))?;
        Ok(ContentStack {
            packs: mounted(&order),
            content,
            sources,
        })
    }

    /// Validates a ready plan as the kit's offline checker does (every
    /// document composed, every error collected); on success the plan is
    /// also mounted for the game's own rules.
    pub fn check(self, plan: &ResolvedPlan) -> Result<ContentStack, ContentError> {
        let Self { found, sources, .. } = self;
        let order = ordered(&found, plan)?;
        reject_nested_documents(&order)?;
        let packs: Vec<&OpenPack<PendulumExt>> = order.iter().map(|f| &f.pack).collect();
        let mut sources = sources;
        let report: Report = check(
            &content_spec(),
            &packs,
            &LoadOptions::default(),
            &mut sources,
        );
        if !report.is_ok() {
            return Err(ContentError::pack(report, &sources));
        }
        let content = load(
            &content_spec(),
            &packs,
            &LoadOptions::default(),
            &mut sources,
        )
        .map_err(|report| ContentError::pack(report, &sources))?;
        Ok(ContentStack {
            packs: mounted(&order),
            content,
            sources,
        })
    }
}

/// Refuses JSON documents placed inside subfolders of flat document directories
/// (`data/dialogue`, `maps`, `palettes`, `sprites`) in both roots and overlays.
fn reject_nested_documents(order: &[&FoundPack]) -> Result<(), ContentError> {
    let flat_dirs: [&str; 4] = [DIALOGUE.1, FAMILIES[0].1, FAMILIES[1].1, FAMILIES[2].1];
    let mut files = Vec::new();
    for found in order {
        let Ok(paths) = found.pack.source.list() else {
            continue;
        };
        let is_overlay = matches!(found.pack.manifest.kind, PackKind::Overlay);
        for rel in paths {
            let s = rel.as_str();
            if !s.ends_with(".json") {
                continue;
            }
            let inner = if is_overlay {
                s.strip_prefix("patches/")
            } else {
                Some(s)
            };
            let Some(inner) = inner else {
                continue;
            };
            for dir in flat_dirs {
                let Some(rest) = inner.strip_prefix(dir).and_then(|r| r.strip_prefix('/')) else {
                    continue;
                };
                if rest.contains('/') {
                    let expected = if is_overlay {
                        format!("patches/{dir}")
                    } else {
                        dir.to_owned()
                    };
                    files.push((
                        found.dir.join(s),
                        format!(
                            "nested document '{s}' is not allowed; place JSON files directly inside '{expected}/'"
                        ),
                    ));
                    break;
                }
            }
        }
    }
    if files.is_empty() {
        Ok(())
    } else {
        Err(ContentError::NestedDocuments { files })
    }
}

/// The packs of a ready plan, in load order.
fn ordered<'a>(
    found: &'a [FoundPack],
    plan: &ResolvedPlan,
) -> Result<Vec<&'a FoundPack>, ContentError> {
    if plan.status != PlanStatus::Ready {
        return Err(ContentError::LoadOrder {
            message: describe_plan(plan),
            plan: Box::new(plan.clone()),
        });
    }
    Ok(plan
        .load_order
        .iter()
        .map(|id| {
            found
                .iter()
                .find(|f| f.pack.manifest.id == *id)
                .expect("a ready plan names opened packs only")
        })
        .collect())
}

fn mounted(order: &[&FoundPack]) -> Vec<MountedPack> {
    order
        .iter()
        .map(|f| MountedPack {
            root: f.dir.clone(),
            manifest: f.pack.manifest.clone(),
        })
        .collect()
}

/// A plan's problems in one message, with the one-click order when there is
/// one.
pub fn describe_plan(plan: &ResolvedPlan) -> String {
    let mut out = String::from("load order refused:");
    for error in &plan.errors {
        let _ = match error {
            PlanError::InvalidPack { source, error }
                if matches!(*error.kind, KitPackErrorKind::LegacyManifest { .. }) =>
            {
                write!(
                    out,
                    " {source} still uses the old pack.json layout (re-import a base pack; convert a mod to mod.json as docs/MODDING.md describes);"
                )
            }
            PlanError::InvalidPack { source, error } => {
                write!(out, " {source} is not a valid pack ({error});")
            }
            PlanError::DuplicateId { id, sources } => {
                write!(
                    out,
                    " pack id '{id}' is declared by {};",
                    sources.join(", ")
                )
            }
            PlanError::RootInMods { id, kind } => {
                write!(
                    out,
                    " '{id}' is a second {kind:?} root (only one root loads);"
                )
            }
            PlanError::NoRoot => write!(out, " no base, sandbox or total conversion pack to load;"),
            PlanError::MultipleTotalConversions { ids } => write!(
                out,
                " more than one total conversion is enabled ({});",
                join(ids)
            ),
            PlanError::LoadBeforeRoot { id, root } => {
                write!(out, " '{id}' asks to load before the root '{root}';")
            }
            PlanError::RuleCycle { edges } => write!(
                out,
                " the packs' rules form a cycle ({});",
                edges
                    .iter()
                    .map(|e| format!("{} before {} ({:?})", e.from, e.to, e.kind))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            other => write!(out, " {other:?};"),
        };
    }
    for missing in &plan.missing {
        let why = match &missing.problem {
            MissingProblem::Absent => "not installed".to_owned(),
            MissingProblem::Disabled => "not active".to_owned(),
            MissingProblem::Incompatible { found } => format!("found version {found}"),
            MissingProblem::RootCannotRequire => "a root cannot require a pack".to_owned(),
            other => format!("{other:?}"),
        };
        let _ = write!(
            out,
            " '{}' requires '{}' {} ({why});",
            missing.dependent, missing.dependency, missing.range
        );
    }
    for conflict in &plan.conflicts {
        let _ = write!(
            out,
            " '{}' conflicts with '{}' {};",
            conflict.declared_by, conflict.other, conflict.range
        );
    }
    for cycle in &plan.violations {
        let _ = write!(
            out,
            " the order breaks a rule ({});",
            cycle
                .iter()
                .map(|e| format!("{} before {} ({:?})", e.from, e.to, e.kind))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if let Some(suggestion) = &plan.suggestion {
        let order: Vec<String> = suggestion
            .entries
            .iter()
            .filter(|e| e.enabled)
            .map(|e| e.id.to_string())
            .collect();
        let _ = write!(out, " suggested order: {}", order.join(", "));
    }
    out.trim_end_matches(';').to_owned()
}

/// What the resolver changed in the player's saved list, for a notice:
/// entries naming no pack (dropped) and packs found since (enabled).
pub fn describe_adjustments(plan: &ResolvedPlan) -> Option<String> {
    let mut dropped = Vec::new();
    let mut added = Vec::new();
    for adjustment in &plan.adjustments {
        match adjustment {
            Adjustment::StaleEntryDropped { id } => dropped.push(id.clone()),
            Adjustment::NewModEnabled { id } => added.push(id.clone()),
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if !dropped.is_empty() {
        parts.push(format!(
            "mod list entries with no pack were dropped: {}",
            join(&dropped)
        ));
    }
    if !added.is_empty() {
        parts.push(format!(
            "new packs were found and enabled: {}",
            join(&added)
        ));
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

fn join(ids: &[PackId]) -> String {
    ids.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}
