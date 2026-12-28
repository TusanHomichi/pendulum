//! Single-boundary bounded [`PackSource`] wrapper enforcing non-blocking
//! regular-file opens (`kit_io::open_regular_under_root`) and pre-allocation
//! byte caps across mount, `AssetConflict`, `stack_fingerprint`, WASM, and
//! shader reads.

use std::fmt;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kit_diag::{FileId, SourceMap};
use kit_pack::catalog::PackCatalog;
use kit_pack::content::ContentSpec;
use kit_pack::discovery::open_pack;
use kit_pack::loader::{Content, LoadOptions, load, load_checked};
use kit_pack::manifest::MANIFEST_FILE;
use kit_pack::report::{KitPackError, KitPackErrorKind, Report};
use kit_pack::resolver::{PlanStatus, ResolvedPlan};
use kit_pack::source::{PackSource, RelPath, SourceError, SourceErrorKind};
use kit_ui::ShaderLimits;
use pendulum_schema::PendulumExt;

use crate::wasm_providers::pendulum_wasm_policy;

use super::MountedPack;

/// General pre-allocation byte cap for non-WASM, non-WGSL pack assets (16 MiB).
pub const MAX_PACK_ASSET_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
struct AssetSizeExceededError {
    size: u64,
    limit: usize,
}

impl fmt::Display for AssetSizeExceededError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "asset is {} bytes, exceeding maximum of {} bytes",
            self.size, self.limit
        )
    }
}

impl std::error::Error for AssetSizeExceededError {}

/// [`PackSource`] decorator enforcing per-extension byte caps BEFORE allocating
/// full file buffers (`.wasm` <= 2 MiB, `.wgsl` <= 64 KiB, general <= 16 MiB)
/// using single-FD `kit_io::open_regular_under_root` on disk-backed packs.
pub struct BoundedPackSource {
    inner: Arc<dyn PackSource>,
    cached_manifest: Option<Arc<[u8]>>,
}

impl BoundedPackSource {
    /// Wraps `inner` with Pendulum's pre-allocation file-size and regular-file bounds.
    #[must_use]
    pub fn new(inner: Arc<dyn PackSource>) -> Self {
        Self {
            inner,
            cached_manifest: None,
        }
    }

    fn with_cached_manifest(inner: Arc<dyn PackSource>, manifest_bytes: Vec<u8>) -> Self {
        Self {
            inner,
            cached_manifest: Some(manifest_bytes.into()),
        }
    }

    /// Maximum allowed file size in bytes for `path`.
    #[must_use]
    pub fn max_bytes_for(path: &RelPath) -> usize {
        match path.extension() {
            Some("wasm") => pendulum_wasm_policy().max_module_bytes,
            Some("wgsl") => ShaderLimits::default().max_wgsl_bytes,
            _ => MAX_PACK_ASSET_BYTES,
        }
    }

    fn size_error(&self, path: &RelPath, size: u64, limit: usize) -> SourceError {
        SourceError {
            source_label: self.inner.label().to_owned(),
            path: Some(path.as_str().to_owned()),
            kind: SourceErrorKind::Container(Arc::new(AssetSizeExceededError { size, limit })),
        }
    }
}

impl PackSource for BoundedPackSource {
    fn label(&self) -> &str {
        self.inner.label()
    }

    fn path(&self) -> Option<&Path> {
        self.inner.path()
    }

    fn list(&self) -> Result<Vec<RelPath>, SourceError> {
        self.inner.list()
    }

    fn read(&self, path: &RelPath) -> Result<Vec<u8>, SourceError> {
        if path.as_str() == MANIFEST_FILE
            && let Some(cached) = &self.cached_manifest
        {
            return Ok(cached.to_vec());
        }
        let max_bytes = Self::max_bytes_for(path);
        if let Some(root) = self.inner.path()
            && root.is_dir()
        {
            let segments: Vec<&str> = path.segments().collect();
            let file = kit_io::open_regular_under_root(root, &segments).map_err(|err| {
                let kind = match err {
                    kit_io::RegularOpenError::NotFound => SourceErrorKind::NotFound,
                    kit_io::RegularOpenError::Symlink => SourceErrorKind::Symlink,
                    kit_io::RegularOpenError::NotRegularFile => SourceErrorKind::NotRegularFile,
                    kit_io::RegularOpenError::Io(e) => SourceErrorKind::Io(e.kind()),
                };
                SourceError {
                    source_label: self.inner.label().to_owned(),
                    path: Some(path.as_str().to_owned()),
                    kind,
                }
            })?;
            let meta = file.metadata().map_err(|e| SourceError {
                source_label: self.inner.label().to_owned(),
                path: Some(path.as_str().to_owned()),
                kind: SourceErrorKind::Io(e.kind()),
            })?;
            let max_u64 = max_bytes as u64;
            if meta.len() > max_u64 {
                return Err(self.size_error(path, meta.len(), max_bytes));
            }
            let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
            file.take(max_u64.saturating_add(1))
                .read_to_end(&mut buf)
                .map_err(|e| SourceError {
                    source_label: self.inner.label().to_owned(),
                    path: Some(path.as_str().to_owned()),
                    kind: SourceErrorKind::Io(e.kind()),
                })?;
            if buf.len() > max_bytes {
                return Err(self.size_error(path, buf.len() as u64, max_bytes));
            }
            return Ok(buf);
        }

        let bytes = self.inner.read(path)?;
        if bytes.len() > max_bytes {
            return Err(self.size_error(path, bytes.len() as u64, max_bytes));
        }
        Ok(bytes)
    }
}

/// Failure mounting or checking a resolved plan through [`BoundedPackSource`].
#[derive(Debug)]
pub enum BoundedPlanError {
    /// Plan is not ready or is stale/incompatible with the opened catalog.
    InvalidPlan { stale_ready: bool },
    /// Re-opening a pack through [`BoundedPackSource`] failed (e.g. manifest
    /// changed or vanished on disk).
    Reopen { dir: PathBuf, error: KitPackError },
    /// `kit-pack` loader/checker reported content errors.
    Report(Report),
}

/// Mounts or checks `plan` from `catalog` with every pack source wrapped in
/// [`BoundedPackSource`], guaranteeing pre-allocation byte caps across mount,
/// `AssetConflict`, `stack_fingerprint`, WASM, and shader reads.
pub fn load_bounded_plan(
    catalog: &mut PackCatalog<PendulumExt>,
    spec: &ContentSpec,
    plan: &ResolvedPlan,
    options: &LoadOptions,
    check_only: bool,
) -> Result<(Content, Vec<MountedPack>, Vec<FileId>), BoundedPlanError> {
    let Some(order) = catalog.packs_for_plan(plan) else {
        return Err(BoundedPlanError::InvalidPlan {
            stale_ready: plan.status == PlanStatus::Ready,
        });
    };
    let expected: Vec<_> = order
        .into_iter()
        .map(|pack| {
            let root = pack
                .path()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(pack.source.label()));
            let cached_manifest = catalog
                .sources()
                .file(pack.manifest_file)
                .map(|f| f.text.as_bytes().to_vec());
            (
                root,
                Arc::clone(&pack.source),
                pack.manifest.id.clone(),
                pack.manifest.version.clone(),
                pack.manifest.kind,
                pack.manifest_file,
                cached_manifest,
            )
        })
        .collect();

    let mut bounded_packs = Vec::with_capacity(expected.len());
    let mut mounted = Vec::with_capacity(expected.len());
    let mut manifest_files = Vec::with_capacity(expected.len());

    let mut scratch_sources = SourceMap::new();
    for (
        root,
        raw_source,
        expected_id,
        expected_ver,
        expected_kind,
        orig_manifest_file,
        cached_manifest,
    ) in expected
    {
        let bounded_source: Arc<dyn PackSource> = match cached_manifest {
            Some(bytes) => Arc::new(BoundedPackSource::with_cached_manifest(raw_source, bytes)),
            None => Arc::new(BoundedPackSource::new(raw_source)),
        };
        let mut opened =
            open_pack::<PendulumExt>(bounded_source, &mut scratch_sources).map_err(|error| {
                BoundedPlanError::Reopen {
                    dir: root.clone(),
                    error,
                }
            })?;
        if opened.manifest.id != expected_id
            || opened.manifest.version != expected_ver
            || opened.manifest.kind != expected_kind
        {
            return Err(BoundedPlanError::Reopen {
                dir: root,
                error: KitPackError::from(KitPackErrorKind::BadLoadOrder {
                    index: bounded_packs.len(),
                    kind: opened.manifest.kind,
                }),
            });
        }
        // Preserve the original FileId in `catalog.sources()` so `mod.json` is
        // parsed once in the shared SourceMap.
        opened.manifest_file = orig_manifest_file;
        mounted.push(MountedPack {
            root,
            manifest: opened.manifest.clone(),
        });
        manifest_files.push(orig_manifest_file);
        bounded_packs.push(opened);
    }

    let sources = catalog.sources_mut();
    let refs: Vec<&_> = bounded_packs.iter().collect();
    let content = if check_only {
        load_checked(spec, &refs, options, sources)
    } else {
        load(spec, &refs, options, sources)
    }
    .map_err(BoundedPlanError::Report)?;

    Ok((content, mounted, manifest_files))
}
