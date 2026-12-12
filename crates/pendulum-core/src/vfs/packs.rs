//! Opening pack folders and resolving their load order with the kit.
//!
//! Base and sandbox packs are roots: one of them is the default root (the
//! player's choice, else the first base pack, else the first sandbox).
//! Total conversions and overlays are the resolver's candidates, ordered by
//! the player's entries. The kit's resolver alone turns that into a load
//! order; nothing here sorts packs. A folder whose `mod.json` fails is an
//! invalid candidate: the resolver isolates it (it never loads and never
//! blocks the others), and [`describe_adjustments`] tells the player.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kit_diag::SourceMap;
use kit_pack::discovery::{DiscoveryEntry, OpenPack, ScanPath, discover, open_pack};
use kit_pack::loader::{LoadOptions, check, load};
use kit_pack::manifest::{PackId, PackKind};
use kit_pack::report::{KitPackError, KitPackErrorKind, Report};
use kit_pack::resolver::{
    Adjustment, Candidate, InvalidPack, MissingProblem, ModEntry, ModInfo, PlanError, PlanStatus,
    ResolveInput, ResolvedPlan, Strategy, resolve,
};
use kit_pack::source::{DirectorySource, SourceErrorKind};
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
    invalid: Vec<InvalidPack>,
    sources: SourceMap,
}

/// Whether nothing is at `path`. Any other failure to look (a parent folder
/// this user cannot search) reaches discovery, which reports the place as
/// unreadable instead of it passing for a root that is not installed.
fn is_missing(path: &Path) -> bool {
    matches!(std::fs::metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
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
    /// once, with the kit's discovery. Folders in `packs_dir` with no
    /// descriptor are not packs, and an `extra` folder that does not exist
    /// (a base not yet imported) is skipped; a folder that fails to open,
    /// an `extra` folder that cannot be looked at, or a `packs_dir` that
    /// cannot be listed, is kept as an invalid candidate for the player to
    /// see, with the id its `mod.json` claims so a saved entry keeps its
    /// place.
    pub fn scan(packs_dir: &Path, extra: &[PathBuf]) -> Self {
        let places: Vec<ScanPath> = extra
            .iter()
            .filter(|dir| !is_missing(dir))
            .map(|dir| ScanPath::Pack(dir.clone()))
            .chain(std::iter::once(ScanPath::Folder(packs_dir.to_path_buf())))
            .collect();
        let mut sources = SourceMap::default();
        let mut found = Vec::new();
        let mut invalid = Vec::new();
        for entry in discover::<PendulumExt>(&places, &[], &mut sources) {
            match entry {
                DiscoveryEntry::Pack(pack) => found.push(FoundPack {
                    dir: PathBuf::from(pack.source.label()),
                    pack,
                }),
                DiscoveryEntry::Invalid { label, id, error } => {
                    invalid.push(InvalidPack {
                        source: label,
                        id,
                        error,
                    });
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

    /// Folders that failed to open, with the id each claims and why.
    pub fn invalid(&self) -> &[InvalidPack] {
        &self.invalid
    }

    /// Why this scan may have missed packs: the places it could not read
    /// before learning a pack's id ([`has_unreadable_packs`] for a plan).
    /// `None` when it read every place it was given, even if a `mod.json`
    /// failed to validate or a place does not exist. A settings upgrade
    /// against an incomplete scan must not be saved.
    pub fn incomplete(&self) -> Option<String> {
        let unreadable: Vec<&str> = self
            .invalid
            .iter()
            .filter(|pack| is_unreadable(pack))
            .map(|pack| pack.source.as_str())
            .collect();
        (!unreadable.is_empty()).then(|| format!("could not read {}", unreadable.join(", ")))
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
    /// with `root` as the chosen default root. Every base and sandbox folder
    /// is one of the game's roots, so a scanned packs folder holding several
    /// offers a choice of root, and a folder reusing a root's id is refused
    /// as a duplicate instead of one folder silently shadowing the other.
    pub fn plan(&self, root: Option<&PackId>, entries: &[ModEntry]) -> ResolvedPlan {
        let default_root = self.default_root(root);
        let (roots, mods): (Vec<&FoundPack>, Vec<&FoundPack>) =
            self.found.iter().partition(|f| f.is_default_root_kind());
        self.resolve(&roots, default_root, &mods, entries)
    }

    /// The plan for folders given in order (`--pack`, tests): the first base
    /// or sandbox folder is the default root, and every other folder is an
    /// enabled entry in the order given (a second root is refused by the
    /// resolver).
    pub fn plan_in_order(&self) -> ResolvedPlan {
        let default_root = self.found.iter().find(|f| f.is_default_root_kind());
        let mods: Vec<&FoundPack> = self
            .found
            .iter()
            .filter(|f| default_root.is_none_or(|r| !std::ptr::eq(r, *f)))
            .collect();
        let entries: Vec<ModEntry> = mods
            .iter()
            .map(|f| ModEntry {
                id: f.pack.manifest.id.clone(),
                enabled: true,
            })
            .collect();
        self.resolve(default_root.as_slice(), default_root, &mods, &entries)
    }

    /// Resolves `mods` (and every folder that failed to open) over `roots`,
    /// with `default_root` loading unless a total conversion replaces it.
    fn resolve(
        &self,
        roots: &[&FoundPack],
        default_root: Option<&FoundPack>,
        mods: &[&FoundPack],
        entries: &[ModEntry],
    ) -> ResolvedPlan {
        let roots: Vec<ModInfo> = roots.iter().map(|r| ModInfo::of(&r.pack)).collect();
        let mut candidates: Vec<Candidate> = mods
            .iter()
            .map(|f| Candidate::Valid(ModInfo::of(&f.pack)))
            .collect();
        candidates.extend(self.invalid.iter().map(|i| Candidate::Invalid {
            source: i.source.clone(),
            id: i.id.clone(),
            error: i.error.clone(),
        }));
        resolve(
            &ResolveInput {
                roots: &roots,
                default_root: default_root.map(|r| &r.pack.manifest.id),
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
/// (the dialogue directory and every family's) in both roots and overlays.
fn reject_nested_documents(order: &[&FoundPack]) -> Result<(), ContentError> {
    let flat_dirs: Vec<&str> = std::iter::once(DIALOGUE.1)
        .chain(FAMILIES.iter().map(|(_, dir)| *dir))
        .collect();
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
            for &dir in &flat_dirs {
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
            PlanError::UnknownRoot { id } => {
                write!(out, " the chosen root '{id}' is not installed;")
            }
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
            MissingProblem::Invalid => "its mod.json fails to load".to_owned(),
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

/// Whether `pack` failed with a filesystem I/O error before its id could be
/// read: an unreadable `packs/` folder, pack folder or `mod.json`, or a pack
/// symlink whose target is gone (a `mod.json` symlink is refused as a
/// symlink instead, so it is not).
///
/// Workaround until upstream `reborn-kit#6` preserves saved entries across
/// unreadable scan paths and manifests directly in `kit-pack`.
fn is_unreadable(pack: &InvalidPack) -> bool {
    pack.id.is_none()
        && matches!(
            &*pack.error.kind,
            KitPackErrorKind::Source(source) if matches!(source.kind, SourceErrorKind::Io(_))
        )
}

/// Whether any scanned location or pack manifest failed to read due to an I/O
/// error before its id could be determined, leaving saved entries unverified.
pub fn has_unreadable_packs(plan: &ResolvedPlan) -> bool {
    plan.invalid.iter().any(is_unreadable)
}

/// Mod list entries to keep in settings and UI for `plan`: when any scanned
/// location or manifest could not be read due to an I/O error, unverified
/// entries in `saved` stay in order alongside any newly discovered entries
/// rather than being dropped.
pub fn effective_entries(saved: &[ModEntry], plan: &ResolvedPlan) -> Vec<ModEntry> {
    if !has_unreadable_packs(plan) {
        return plan.entries.clone();
    }
    let mut out = saved.to_vec();
    for entry in &plan.entries {
        if !out.iter().any(|existing| existing.id == entry.id) {
            out.push(entry.clone());
        }
    }
    out
}

/// What the resolver changed in the player's saved list, for a notice:
/// entries naming no pack (dropped, or kept when unreadable packs leave them
/// unverified), packs found since (enabled, or left disabled for a total
/// conversion), and folders or manifests it skipped because they failed to read
/// or validate.
pub fn describe_adjustments(plan: &ResolvedPlan) -> Option<String> {
    let mut dropped = Vec::new();
    let mut added = Vec::new();
    let mut added_disabled = Vec::new();
    for adjustment in &plan.adjustments {
        match adjustment {
            Adjustment::StaleEntryDropped { id } => dropped.push(id.clone()),
            Adjustment::NewModEnabled { id } => added.push(id.clone()),
            Adjustment::NewModDisabled { id } => added_disabled.push(id.clone()),
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if !dropped.is_empty() {
        if has_unreadable_packs(plan) {
            parts.push(
                "saved mod list entries were kept until unreadable packs can be read".to_owned(),
            );
        } else {
            parts.push(format!(
                "mod list entries with no pack were dropped: {}",
                join(&dropped)
            ));
        }
    }
    if !added.is_empty() {
        parts.push(format!(
            "new packs were found and enabled: {}",
            join(&added)
        ));
    }
    if !added_disabled.is_empty() {
        parts.push(format!(
            "new total conversions were found and left disabled (enabling one replaces the root): {}",
            join(&added_disabled)
        ));
    }
    parts.extend(plan.invalid.iter().map(describe_invalid));
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// Why a skipped folder or unreadable place does not load.
fn describe_invalid(pack: &InvalidPack) -> String {
    let source = &pack.source;
    if matches!(*pack.error.kind, KitPackErrorKind::LegacyManifest { .. }) {
        format!(
            "{source} still uses the old pack.json layout and was skipped (re-import a base pack; convert a mod to mod.json as docs/MODDING.md describes)"
        )
    } else if is_unreadable(pack) {
        format!(
            "{source} could not be read and was skipped ({})",
            pack.error
        )
    } else {
        format!(
            "{source} is not a valid pack and was skipped ({})",
            pack.error
        )
    }
}

fn join(ids: &[PackId]) -> String {
    ids.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}
