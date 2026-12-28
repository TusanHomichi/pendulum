//! Opening pack folders and resolving their load order with the kit.
//!
//! Delegates discovery, canonical deduplication, incomplete-scan tracking,
//! resolution, and unified-`SourceMap` mounting to [`PackCatalog`]. Base and
//! sandbox packs are selectable roots; total conversions and overlays are the
//! resolver's candidates, ordered by the player's entries. A folder whose
//! `mod.json` fails is isolated as an invalid candidate, and
//! [`describe_adjustments`] tells the player.

use std::path::{Path, PathBuf};

use kit_pack::catalog::PackCatalog;
use kit_pack::discovery::{OpenPack, ScanPath};
use kit_pack::loader::LoadOptions;
use kit_pack::manifest::{PackId, PackKind};
use kit_pack::report::KitPackErrorKind;
use kit_pack::resolver::{InvalidPack, ModEntry, PlanStatus, ResolvedPlan};
use pendulum_schema::PendulumExt;
use pendulum_schema::spec::{DIALOGUE, FAMILIES, content_spec};

use crate::mod_runtime::pendulum_host_capabilities;

use super::bounded_source::{BoundedPlanError, load_bounded_plan};
use super::{ContentError, ContentStack};

enum MountMode {
    Play,
    Check,
}

/// One opened pack folder from the kit's catalog.
pub type FoundPack = kit_pack::catalog::FoundPack<PendulumExt>;

/// Pack folders opened for one plan and mount, backed by [`PackCatalog`].
#[derive(Debug)]
pub struct PackSet {
    catalog: PackCatalog<PendulumExt>,
}

impl PackSet {
    /// Opens exactly these folders, in this order (a folder named twice is
    /// opened once). Every folder must hold a valid `mod.json`.
    pub fn open_dirs<I, P>(dirs: I) -> Result<Self, ContentError>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let catalog = PackCatalog::open_dirs(dirs).map_err(|(dir, error)| ContentError::Open {
            dir,
            error: Box::new(error),
        })?;
        Ok(Self { catalog })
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
            .filter_map(|dir| ScanPath::optional_pack(dir))
            .chain(std::iter::once(ScanPath::Folder(packs_dir.to_path_buf())))
            .collect();
        Self {
            catalog: PackCatalog::scan(&places, &[]),
        }
    }

    /// The underlying kit pack catalog.
    pub fn catalog(&self) -> &PackCatalog<PendulumExt> {
        &self.catalog
    }

    /// Every opened pack, roots included.
    pub fn found(&self) -> &[FoundPack] {
        self.catalog.found()
    }

    /// Folders that failed to open, with the id each claims and why.
    pub fn invalid(&self) -> &[InvalidPack] {
        self.catalog.invalid()
    }

    /// Why this scan may have missed packs: the places it could not read
    /// before learning a pack's id ([`has_unreadable_packs`] for a plan).
    /// `None` when it read every place it was given, even if a `mod.json`
    /// failed to validate or a place does not exist. A settings upgrade
    /// against an incomplete scan must not be saved.
    pub fn incomplete(&self) -> Option<String> {
        self.catalog.incomplete()
    }

    /// The opened pack with id `id`.
    pub fn get(&self, id: &PackId) -> Option<&FoundPack> {
        self.catalog.get(id)
    }

    /// The default root: `chosen` when it names a root here, else the first
    /// base pack, else the first sandbox pack.
    pub fn default_root(&self, chosen: Option<&PackId>) -> Option<&FoundPack> {
        self.catalog.default_root(chosen)
    }

    /// The kit resolver's plan for the player's `entries` over this set,
    /// with `root` as the chosen default root. Every base and sandbox folder
    /// is one of the game's roots, so a scanned packs folder holding several
    /// offers a choice of root, and a folder reusing a root's id is refused
    /// as a duplicate instead of one folder silently shadowing the other.
    pub fn plan(&self, root: Option<&PackId>, entries: &[ModEntry]) -> ResolvedPlan {
        self.catalog.plan(&[], root, entries)
    }

    /// The plan for folders given in order (`--pack`, tests): the first root
    /// folder is the default root, and every other folder is an enabled entry
    /// in the order given (a second root is refused by the resolver).
    pub fn plan_in_order(&self) -> ResolvedPlan {
        self.catalog.plan_in_order(&[])
    }

    /// Loads a ready plan through the kit.
    pub fn mount(self, plan: &ResolvedPlan) -> Result<ContentStack, ContentError> {
        self.mount_with(plan, MountMode::Play)
    }

    /// Validates a ready plan as the kit's offline checker does (every
    /// document composed, every error collected); on success the plan is
    /// also mounted for the game's own rules.
    pub fn check(self, plan: &ResolvedPlan) -> Result<ContentStack, ContentError> {
        self.mount_with(plan, MountMode::Check)
    }

    fn mount_with(
        mut self,
        plan: &ResolvedPlan,
        mode: MountMode,
    ) -> Result<ContentStack, ContentError> {
        let Some(order) = self.catalog.packs_for_plan(plan) else {
            let message = if plan.status == PlanStatus::Ready {
                "resolved load-order plan is stale or incompatible with the opened pack catalog"
                    .to_owned()
            } else {
                describe_plan(plan)
            };
            return Err(ContentError::LoadOrder {
                message,
                plan: Box::new(plan.clone()),
            });
        };
        reject_nested_documents(&order)?;
        let options = LoadOptions {
            host_caps: pendulum_host_capabilities(),
            ..LoadOptions::default()
        };
        let (content, packs, manifest_files) = load_bounded_plan(
            &mut self.catalog,
            &content_spec(),
            plan,
            &options,
            matches!(mode, MountMode::Check),
        )
        .map_err(|err| match err {
            BoundedPlanError::InvalidPlan { stale_ready } => ContentError::LoadOrder {
                message: if stale_ready {
                    "resolved load-order plan is stale or incompatible with the opened pack catalog"
                        .to_owned()
                } else {
                    describe_plan(plan)
                },
                plan: Box::new(plan.clone()),
            },
            BoundedPlanError::Reopen { dir, error } => ContentError::Open {
                dir,
                error: Box::new(error),
            },
            BoundedPlanError::Report(report) => ContentError::pack(report, self.catalog.sources()),
        })?;
        let sources = self.catalog.into_sources();
        Ok(ContentStack {
            packs,
            manifest_files,
            content,
            sources,
            staged_wasm: std::sync::OnceLock::new(),
        })
    }
}

/// Refuses JSON documents placed inside subfolders of flat document directories
/// (the dialogue directory and every family's) in both roots and overlays.
fn reject_nested_documents(order: &[&OpenPack<PendulumExt>]) -> Result<(), ContentError> {
    let flat_dirs: Vec<&str> = std::iter::once(DIALOGUE.1)
        .chain(FAMILIES.iter().map(|(_, dir)| *dir))
        .collect();
    let mut files = Vec::new();
    for pack in order {
        let Ok(paths) = pack.source.list() else {
            continue;
        };
        let pack_dir = pack
            .path()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(pack.source.label()));
        let is_overlay = matches!(pack.manifest.kind, PackKind::Overlay);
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
                        pack_dir.join(s),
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

/// A plan's problems in one message, with the one-click order when there is
/// one.
pub fn describe_plan(plan: &ResolvedPlan) -> String {
    plan.describe_plan()
}

/// Whether any scanned location or pack manifest failed to read due to an I/O
/// error before its id could be determined, leaving saved entries unverified.
pub fn has_unreadable_packs(plan: &ResolvedPlan) -> bool {
    plan.has_unreadable()
}

/// What the resolver changed in the player's saved list, for a notice.
pub fn describe_adjustments(plan: &ResolvedPlan) -> Option<String> {
    let mut note = plan.describe_adjustments()?;
    if plan
        .invalid
        .iter()
        .any(|p| matches!(*p.error.kind, KitPackErrorKind::LegacyManifest { .. }))
    {
        note.push_str(
            " (re-import a base pack; convert a mod to mod.json as docs/MODDING.md describes)",
        );
    }
    Some(note)
}
