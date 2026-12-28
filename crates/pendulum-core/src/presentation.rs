//! Phase 4 (`kit-ui`): pure-Rust presentation composition for pack-authored
//! `themes/*.json`, `audio_cues/*.json`, and validated `.wgsl` shader overrides.
//!
//! All three presentation seams live in `pendulum-core` with zero Bevy
//! dependencies so headless validation, CLI tools, tests, and the Bevy client
//! share identical semantics and diagnostics.

use std::collections::BTreeMap;

use kit_pack::error::Seg;
use kit_pack::key::Key;
use kit_pack::loader::{Content, FileRole, SemanticClaim};
use kit_pack::manifest::PackId;
use kit_pack::report::KitPackErrorKind;
use kit_pack::source::RelPath;
use kit_ui::{
    AudioBus, AudioCueError, AudioCueLimits, AudioCueSpec, AudioCueTable, ResolvedAudioCue, Rgba8,
    ShaderLimits, ShaderRegistry, ShaderSlotSpec, ShaderStage, ThemeError, ThemeLimits, ThemeSpec,
};
use pendulum_schema::{AudioCueBusDef, AudioCuesFileDef, ThemeFileDef};

use crate::vfs::family_docs;

/// Built-in post-processing CRT shader slot (`assets/shaders/post.crt.wgsl`).
pub const SHADER_SLOT_POST_CRT: &str = "post.crt";
/// Built-in battle effect fragment shader slot (`assets/shaders/battle.effect.wgsl`).
pub const SHADER_SLOT_BATTLE_EFFECT: &str = "battle.effect";

/// Default audio extension priority order used by [`CompiledPresentation::resolve_audio_cue`].
pub const DEFAULT_AUDIO_CUE_EXTENSIONS: &[&str] = &["ogg", "wav", "flac", "spc"];

/// Built-in fallback WGSL shader for the `"battle.effect"` sprite/effect slot.
pub const BUILTIN_BATTLE_EFFECT_WGSL: &str = r#"
@fragment
fn fs_main(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> {
    return color;
}
"#;

/// Built-in minimal fallback WGSL shader used by headless validation for `"post.crt"`.
pub const HEADLESS_POST_CRT_FALLBACK_WGSL: &str = r#"
@fragment
fn fragment(@builtin(position) frag_coord: vec4<f32>, @location(2) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let _p = frag_coord.xy + uv;
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);
}
"#;

/// Default moddable SNES JRPG window chrome palette for
/// [`kit_ui::UiTrustZone::Moddable`] gameplay UI (shared between headless
/// merged-theme validation and the Bevy client).
#[must_use]
pub fn pendulum_default_moddable_theme() -> ThemeSpec {
    let mut theme = ThemeSpec::default();
    theme
        .colors
        .insert("panel.outer_bg".to_owned(), Rgba8::new(8, 13, 36, 245));
    theme.colors.insert(
        "panel.outer_border".to_owned(),
        Rgba8::new(235, 224, 189, 255),
    );
    theme
        .colors
        .insert("panel.inner_bg".to_owned(), Rgba8::new(18, 31, 77, 245));
    theme.colors.insert(
        "panel.inner_border".to_owned(),
        Rgba8::new(112, 153, 224, 255),
    );
    theme.colors.insert(
        "panel.battle_inner_bg".to_owned(),
        Rgba8::new(15, 28, 69, 242),
    );
    theme
        .colors
        .insert("text.header".to_owned(), Rgba8::new(250, 219, 117, 255));
    theme
        .colors
        .insert("text.body".to_owned(), Rgba8::new(245, 247, 252, 255));
    theme
        .colors
        .insert("text.hint".to_owned(), Rgba8::new(194, 209, 232, 255));
    theme
        .colors
        .insert("hp.ok".to_owned(), Rgba8::new(242, 247, 252, 255));
    theme
        .colors
        .insert("hp.low".to_owned(), Rgba8::new(255, 194, 71, 255));
    theme
        .colors
        .insert("hp.ko".to_owned(), Rgba8::new(240, 97, 92, 255));
    theme
        .colors
        .insert("mp.accent".to_owned(), Rgba8::new(158, 224, 255, 255));
    theme.spacing.insert("panel.padding".to_owned(), 8);
    theme.borders.insert("panel.frame".to_owned(), 2);
    theme
}

/// One validation or semantic-conflict issue in `themes/*.json` or `audio_cues/*.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentationIssue {
    /// Diagnostic code (`"vfs.theme"`, `"vfs.audio_cues"`, `"vfs.conflict"`, `"vfs.duplicate_id"`).
    pub code: &'static str,
    /// Logical document path, when attributed to a file.
    pub doc: Option<String>,
    /// Owning layer index (0 = root, 1+ = overlays), when known.
    pub layer: Option<usize>,
    /// Human-readable error message.
    pub message: String,
}

/// One real I/O, size-cap, or UTF-8 failure encountered while reading a pack
/// shader override before static WGSL validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderLoadError {
    /// Target shader slot id (e.g. `"post.crt"`).
    pub slot_id: String,
    /// Owning pack id of the rejected asset.
    pub owner: PackId,
    /// Pack-relative asset path (e.g. `"shaders/post.crt.wgsl"`).
    pub asset_path: String,
    /// Real I/O, size-cap, or UTF-8 decode error message.
    pub message: String,
}

/// One successfully read, bounded, UTF-8 pack shader source ready for static
/// and GPU/Naga validation (eliminates reopening the shader asset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadPackShader {
    /// Target shader slot id (e.g. `"post.crt"`).
    pub slot_id: String,
    /// Owning pack id of the shader asset.
    pub owner: PackId,
    /// Pack-relative asset path (e.g. `"shaders/post.crt.wgsl"`).
    pub asset_path: String,
    /// Validated UTF-8 WGSL source text bounded by `ShaderLimits::max_wgsl_bytes`.
    pub wgsl: String,
}

/// Result of loading pack shader overrides: the resolved [`ShaderRegistry`]
/// plus any real I/O, size-cap, or UTF-8 errors encountered before WGSL parsing.
#[derive(Debug)]
pub struct ShaderLoadOutcome {
    /// Populated registry (rejected slots remain on their built-in fallback).
    pub registry: ShaderRegistry,
    /// Real asset read / size-cap / UTF-8 errors (never fabricated WGSL text).
    pub load_errors: Vec<ShaderLoadError>,
}

/// Composed, validated presentation overrides for one mounted pack stack.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompiledPresentation {
    /// Merged, validated `kit-ui` theme overrides for `UiTrustZone::Moddable` UI.
    pub theme: ThemeSpec,
    /// Merged, validated `kit-ui` logical audio cue routing table.
    pub audio_cues: AudioCueTable,
    /// Per-token owning pack IDs for theme tokens (`"theme:color:<k>"`,
    /// `"theme:spacing:<k>"`, `"theme:border:<k>"`, `"theme:font:<k>"`).
    pub theme_owners: BTreeMap<String, String>,
    /// Per-cue owning pack IDs for logical audio cues.
    pub audio_cue_owners: BTreeMap<String, String>,
}

impl CompiledPresentation {
    /// Resolves logical `cue_id` against mounted pack assets in `content` using
    /// [`DEFAULT_AUDIO_CUE_EXTENSIONS`] (`ogg`, `wav`, `flac`, `spc`) with
    /// layer-first precedence and automatic `fallback_stem` support.
    #[must_use]
    pub fn resolve_audio_cue(&self, cue_id: &str, content: &Content) -> Option<ResolvedAudioCue> {
        self.audio_cues
            .resolve(cue_id, content, DEFAULT_AUDIO_CUE_EXTENSIONS)
    }

    /// Resolves logical `cue_id` against mounted pack assets using an explicit
    /// extension priority list.
    #[must_use]
    pub fn resolve_audio_cue_with_extensions(
        &self,
        cue_id: &str,
        content: &Content,
        preferred_extensions: &[&str],
    ) -> Option<ResolvedAudioCue> {
        self.audio_cues
            .resolve(cue_id, content, preferred_extensions)
    }
}

fn doc_introducing_layer(content: &Content, doc_name: &str) -> usize {
    for (layer, pack_files) in content.packs.iter().enumerate() {
        if pack_files.files.iter().any(|file| {
            file.target.as_str() == doc_name && matches!(file.role, FileRole::Doc | FileRole::Added)
        }) {
            return layer;
        }
    }
    0
}

fn slot_owning_layer(content: &Content, doc_name: &str, field_name: &str, key: &str) -> usize {
    if let Some(ledger) = content.ledger() {
        let path = [
            Seg::Doc(doc_name.to_owned()),
            Seg::Field(field_name.to_owned()),
            Seg::Key(Key::str(key)),
        ];
        if let Some(mod_ix) = ledger.last_writer_within(&path) {
            return mod_ix as usize + 1;
        }
    }
    doc_introducing_layer(content, doc_name)
}

fn convert_bus(bus: AudioCueBusDef) -> AudioBus {
    match bus {
        AudioCueBusDef::Music => AudioBus::Music,
        AudioCueBusDef::Sfx => AudioBus::Sfx,
        AudioCueBusDef::Voice => AudioBus::Voice,
        AudioCueBusDef::Ambient => AudioBus::Ambient,
        AudioCueBusDef::Ui => AudioBus::Ui,
    }
}

enum ThemeEntry {
    Color(String, Rgba8),
    Spacing(String, u16),
    Border(String, u16),
    Font(String, String),
}

/// Decodes, conflict-classifies, and validates all `themes/*.json` and
/// `audio_cues/*.json` documents in `content`, including validation of the
/// merged `(default_moddable + pack_overlay)` theme against [`ThemeLimits`].
///
/// # Errors
///
/// Collects all decode errors, invalid hex colors, `kit-ui` limit/key/stem
/// violations, intra-pack duplicates, and cross-overlay unordered conflicts.
pub fn compile_stack_presentation(
    content: &Content,
) -> Result<CompiledPresentation, Vec<PresentationIssue>> {
    let mut issues = Vec::new();
    let mut out = CompiledPresentation::default();

    compile_themes(content, &mut out, &mut issues);
    compile_audio_cues(content, &mut out, &mut issues);

    if issues.is_empty() {
        Ok(out)
    } else {
        Err(issues)
    }
}

fn lookup_theme_source(
    sources: &BTreeMap<String, (String, usize)>,
    theme: &ThemeSpec,
    limits: &ThemeLimits,
    err: &ThemeError,
    category_fallbacks: &BTreeMap<&'static str, (String, usize)>,
    fallback: Option<&(String, usize)>,
) -> (Option<String>, Option<usize>) {
    let prefixed: Option<String> = match err {
        ThemeError::InvalidFontStem { key, .. } => Some(format!("font:{key}")),
        ThemeError::MetricOutOfRange { key, value, .. } => {
            if theme.spacing.get(key) == Some(value) && *value > limits.max_metric_px {
                Some(format!("spacing:{key}"))
            } else if theme.borders.get(key) == Some(value) && *value > limits.max_metric_px {
                Some(format!("border:{key}"))
            } else if sources.contains_key(&format!("spacing:{key}")) {
                Some(format!("spacing:{key}"))
            } else {
                Some(format!("border:{key}"))
            }
        }
        ThemeError::InvalidTokenKey { key } => {
            if theme.colors.contains_key(key) {
                Some(format!("color:{key}"))
            } else if theme.spacing.contains_key(key) {
                Some(format!("spacing:{key}"))
            } else if theme.borders.contains_key(key) {
                Some(format!("border:{key}"))
            } else if theme.fonts.contains_key(key) {
                Some(format!("font:{key}"))
            } else {
                None
            }
        }
        ThemeError::LimitExceeded { limit, .. } => {
            let cat = if limit.contains("color") {
                Some("color")
            } else if limit.contains("spacing") {
                Some("spacing")
            } else if limit.contains("border") {
                Some("border")
            } else if limit.contains("font") {
                Some("font")
            } else {
                None
            };
            if let Some(c) = cat
                && let Some((doc, layer)) = category_fallbacks.get(c)
            {
                return (Some(doc.clone()), Some(*layer));
            }
            None
        }
        _ => None,
    };
    if let Some(k) = prefixed
        && let Some((doc, layer)) = sources.get(&k)
    {
        return (Some(doc.clone()), Some(*layer));
    }
    match fallback {
        Some((doc, layer)) => (Some(doc.clone()), Some(*layer)),
        None => (None, None),
    }
}

fn lookup_cue_source(
    sources: &BTreeMap<String, (String, usize)>,
    err: &AudioCueError,
    fallback: Option<&(String, usize)>,
) -> (Option<String>, Option<usize>) {
    let key = match err {
        AudioCueError::InvalidCueId { cue_id }
        | AudioCueError::InvalidAssetStem { cue_id, .. }
        | AudioCueError::VolumeOutOfRange { cue_id, .. }
        | AudioCueError::PitchOutOfRange { cue_id, .. } => Some(cue_id.as_str()),
        _ => None,
    };
    if let Some(k) = key
        && let Some((doc, layer)) = sources.get(k)
    {
        return (Some(doc.clone()), Some(*layer));
    }
    match fallback {
        Some((doc, layer)) => (Some(doc.clone()), Some(*layer)),
        None => (None, None),
    }
}

fn compile_themes(
    content: &Content,
    out: &mut CompiledPresentation,
    issues: &mut Vec<PresentationIssue>,
) {
    let docs = match family_docs::<ThemeFileDef>(content, "themes") {
        Ok(docs) => docs,
        Err(err) => {
            issues.push(PresentationIssue {
                code: "vfs.theme",
                doc: None,
                layer: None,
                message: err.to_string(),
            });
            return;
        }
    };
    if docs.is_empty() {
        return;
    }

    let mut claims = Vec::new();
    let mut entries: Vec<(ThemeEntry, String, usize)> = Vec::new();
    let mut last_source: Option<(String, usize)> = None;

    for (doc_name, theme_file) in docs {
        for (key, raw_hex) in &theme_file.colors {
            let layer = slot_owning_layer(content, &doc_name, "colors", key);
            last_source = Some((doc_name.clone(), layer));
            match Rgba8::parse_hex(raw_hex) {
                Ok(rgba) => {
                    claims.push(SemanticClaim::from_bytes(
                        format!("theme:color:{key}"),
                        layer,
                        doc_name.clone(),
                        rgba.to_hex().as_bytes(),
                    ));
                    entries.push((
                        ThemeEntry::Color(key.clone(), rgba),
                        doc_name.clone(),
                        layer,
                    ));
                }
                Err(err) => issues.push(PresentationIssue {
                    code: "vfs.theme",
                    doc: Some(doc_name.clone()),
                    layer: Some(layer),
                    message: format!("theme color `{key}`: {err}"),
                }),
            }
        }
        for (key, &val) in &theme_file.spacing {
            let layer = slot_owning_layer(content, &doc_name, "spacing", key);
            last_source = Some((doc_name.clone(), layer));
            claims.push(SemanticClaim::from_bytes(
                format!("theme:spacing:{key}"),
                layer,
                doc_name.clone(),
                &val.to_le_bytes(),
            ));
            entries.push((
                ThemeEntry::Spacing(key.clone(), val),
                doc_name.clone(),
                layer,
            ));
        }
        for (key, &val) in &theme_file.borders {
            let layer = slot_owning_layer(content, &doc_name, "borders", key);
            last_source = Some((doc_name.clone(), layer));
            claims.push(SemanticClaim::from_bytes(
                format!("theme:border:{key}"),
                layer,
                doc_name.clone(),
                &val.to_le_bytes(),
            ));
            entries.push((
                ThemeEntry::Border(key.clone(), val),
                doc_name.clone(),
                layer,
            ));
        }
        for (key, stem) in &theme_file.fonts {
            let layer = slot_owning_layer(content, &doc_name, "fonts", key);
            last_source = Some((doc_name.clone(), layer));
            claims.push(SemanticClaim::from_bytes(
                format!("theme:font:{key}"),
                layer,
                doc_name.clone(),
                stem.as_bytes(),
            ));
            entries.push((
                ThemeEntry::Font(key.clone(), stem.clone()),
                doc_name.clone(),
                layer,
            ));
        }
    }

    let classified = content.classify_semantic_resources(&claims);
    collect_semantic_errors("vfs.theme", content, classified.errors, issues);

    let mut key_sources: BTreeMap<String, (String, usize)> = BTreeMap::new();
    let mut category_fallbacks: BTreeMap<&'static str, (String, usize)> = BTreeMap::new();
    for (resource, winner) in classified.winners {
        let (entry, doc_name, layer) = &entries[winner.claim_index];
        let owner_id = content
            .packs
            .get(*layer)
            .map_or("unknown", |p| p.id.as_str())
            .to_owned();
        out.theme_owners.insert(resource, owner_id);
        match entry {
            ThemeEntry::Color(k, v) => {
                key_sources.insert(format!("color:{k}"), (doc_name.clone(), *layer));
                category_fallbacks.insert("color", (doc_name.clone(), *layer));
                out.theme.colors.insert(k.clone(), *v);
            }
            ThemeEntry::Spacing(k, v) => {
                key_sources.insert(format!("spacing:{k}"), (doc_name.clone(), *layer));
                category_fallbacks.insert("spacing", (doc_name.clone(), *layer));
                out.theme.spacing.insert(k.clone(), *v);
            }
            ThemeEntry::Border(k, v) => {
                key_sources.insert(format!("border:{k}"), (doc_name.clone(), *layer));
                category_fallbacks.insert("border", (doc_name.clone(), *layer));
                out.theme.borders.insert(k.clone(), *v);
            }
            ThemeEntry::Font(k, v) => {
                key_sources.insert(format!("font:{k}"), (doc_name.clone(), *layer));
                category_fallbacks.insert("font", (doc_name.clone(), *layer));
                out.theme.fonts.insert(k.clone(), v.clone());
            }
        }
    }

    let limits = ThemeLimits::default();
    if let Err(errs) = out.theme.validate(&limits) {
        for err in errs {
            let (doc, layer) = lookup_theme_source(
                &key_sources,
                &out.theme,
                &limits,
                &err,
                &category_fallbacks,
                last_source.as_ref(),
            );
            issues.push(PresentationIssue {
                code: "vfs.theme",
                doc,
                layer,
                message: err.to_string(),
            });
        }
        return;
    }

    // Also validate merged (default moddable + pack overlay) so a theme that
    // fits alone cannot overflow ThemeLimits when merged onto Pendulum's
    // built-in moddable defaults in the client.
    let mut merged = pendulum_default_moddable_theme();
    merged.colors.extend(out.theme.colors.clone());
    merged.spacing.extend(out.theme.spacing.clone());
    merged.borders.extend(out.theme.borders.clone());
    merged.fonts.extend(out.theme.fonts.clone());
    if let Err(errs) = merged.validate(&limits) {
        for err in errs {
            let (doc, layer) = lookup_theme_source(
                &key_sources,
                &merged,
                &limits,
                &err,
                &category_fallbacks,
                last_source.as_ref(),
            );
            issues.push(PresentationIssue {
                code: "vfs.theme",
                doc,
                layer,
                message: format!("merged moddable theme: {err}"),
            });
        }
    }
}

fn compile_audio_cues(
    content: &Content,
    out: &mut CompiledPresentation,
    issues: &mut Vec<PresentationIssue>,
) {
    let docs = match family_docs::<AudioCuesFileDef>(content, "audio_cues") {
        Ok(docs) => docs,
        Err(err) => {
            issues.push(PresentationIssue {
                code: "vfs.audio_cues",
                doc: None,
                layer: None,
                message: err.to_string(),
            });
            return;
        }
    };
    if docs.is_empty() {
        return;
    }

    let mut claims = Vec::new();
    let mut specs: Vec<(String, AudioCueSpec, String, usize)> = Vec::new();
    let mut last_source: Option<(String, usize)> = None;

    for (doc_name, cues_file) in docs {
        for (cue_id, def) in &cues_file.cues {
            let layer = slot_owning_layer(content, &doc_name, "cues", cue_id);
            last_source = Some((doc_name.clone(), layer));
            let spec = AudioCueSpec {
                bus: convert_bus(def.bus),
                asset_stem: def.asset_stem.clone(),
                volume_pct: def.volume_pct,
                pitch_cents: def.pitch_cents,
                looping: def.looping,
                fallback_stem: def.fallback_stem.clone(),
            };
            let bytes = serde_json::to_vec(&spec).unwrap_or_default();
            claims.push(SemanticClaim::from_bytes(
                format!("audio_cue:{cue_id}"),
                layer,
                doc_name.clone(),
                &bytes,
            ));
            specs.push((cue_id.clone(), spec, doc_name.clone(), layer));
        }
    }

    let classified = content.classify_semantic_resources(&claims);
    collect_semantic_errors("vfs.audio_cues", content, classified.errors, issues);

    let mut cue_sources: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for (_, winner) in classified.winners {
        let (cue_id, spec, doc_name, layer) = &specs[winner.claim_index];
        let owner_id = content
            .packs
            .get(*layer)
            .map_or("unknown", |p| p.id.as_str())
            .to_owned();
        out.audio_cue_owners.insert(cue_id.clone(), owner_id);
        cue_sources.insert(cue_id.clone(), (doc_name.clone(), *layer));
        out.audio_cues.cues.insert(cue_id.clone(), spec.clone());
    }

    if let Err(errs) = out.audio_cues.validate(&AudioCueLimits::default()) {
        for err in errs {
            let (doc, layer) = lookup_cue_source(&cue_sources, &err, last_source.as_ref());
            issues.push(PresentationIssue {
                code: "vfs.audio_cues",
                doc,
                layer,
                message: err.to_string(),
            });
        }
    }
}

fn collect_semantic_errors(
    default_code: &'static str,
    content: &Content,
    errors: Vec<kit_pack::report::KitPackError>,
    issues: &mut Vec<PresentationIssue>,
) {
    for err in errors {
        let (code, doc, layer) = match &*err.kind {
            KitPackErrorKind::SemanticDuplicate(dup) => {
                let layer = content.packs.iter().position(|p| p.id == dup.pack);
                ("vfs.duplicate_id", Some(dup.later_source.clone()), layer)
            }
            KitPackErrorKind::SemanticConflict(conflict) => {
                let layer = content.packs.iter().position(|p| p.id == conflict.later);
                ("vfs.conflict", Some(conflict.later_source.clone()), layer)
            }
            _ => (default_code, None, None),
        };
        issues.push(PresentationIssue {
            code,
            doc,
            layer,
            message: err.to_string(),
        });
    }
}

/// Builds the default built-in [`ShaderSlotSpec`] descriptors for Pendulum's
/// moddable shader slots (`"post.crt"` and `"battle.effect"`).
#[must_use]
pub fn pendulum_shader_slots(builtin_post_crt_wgsl: &str) -> Vec<ShaderSlotSpec> {
    vec![
        ShaderSlotSpec {
            slot_id: SHADER_SLOT_POST_CRT.to_owned(),
            stage: ShaderStage::FragmentPostProcess,
            fragment_entry: "fragment".to_owned(),
            vertex_entry: None,
            builtin_wgsl: builtin_post_crt_wgsl.to_owned(),
        },
        ShaderSlotSpec {
            slot_id: SHADER_SLOT_BATTLE_EFFECT.to_owned(),
            stage: ShaderStage::FragmentSprite,
            fragment_entry: "fs_main".to_owned(),
            vertex_entry: None,
            builtin_wgsl: BUILTIN_BATTLE_EFFECT_WGSL.to_owned(),
        },
    ]
}

/// Reads pack `shaders/<slot_id>.wgsl` assets once through the content's
/// bounded [`kit_pack::PackSource`], validating UTF-8 and size caps without
/// ever fabricating synthetic WGSL strings.
#[must_use]
pub fn read_stack_shader_sources(
    content: &Content,
    slot_ids: &[String],
) -> (Vec<ReadPackShader>, Vec<ShaderLoadError>) {
    let limits = ShaderLimits::default();
    let mut loaded = Vec::new();
    let mut load_errors = Vec::new();
    for slot_id in slot_ids {
        let rel_str = format!("shaders/{slot_id}.wgsl");
        let Ok(rel) = RelPath::parse(&rel_str) else {
            continue;
        };
        let Some(asset) = content.asset(&rel) else {
            continue;
        };
        let Some(owner) = content.packs.get(asset.layer).map(|p| p.id.clone()) else {
            continue;
        };
        let bytes = match asset.read() {
            Ok(bytes) if bytes.len() > limits.max_wgsl_bytes => {
                load_errors.push(ShaderLoadError {
                    slot_id: slot_id.clone(),
                    owner,
                    asset_path: rel_str,
                    message: format!(
                        "shader is {} bytes, exceeding maximum of {} bytes",
                        bytes.len(),
                        limits.max_wgsl_bytes
                    ),
                });
                continue;
            }
            Ok(bytes) => bytes,
            Err(err) => {
                load_errors.push(ShaderLoadError {
                    slot_id: slot_id.clone(),
                    owner,
                    asset_path: rel_str,
                    message: err.to_string(),
                });
                continue;
            }
        };
        let wgsl = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(err) => {
                load_errors.push(ShaderLoadError {
                    slot_id: slot_id.clone(),
                    owner,
                    asset_path: rel_str,
                    message: format!("invalid UTF-8 in WGSL shader: {err}"),
                });
                continue;
            }
        };
        loaded.push(ReadPackShader {
            slot_id: slot_id.clone(),
            owner,
            asset_path: rel_str,
            wgsl,
        });
    }
    (loaded, load_errors)
}

/// Loads and statically validates pack `shaders/<slot_id>.wgsl` asset overrides
/// through `content`'s bounded [`kit_pack::PackSource`], preserving real I/O,
/// size-cap, and UTF-8 errors in [`ShaderLoadOutcome::load_errors`].
#[must_use]
pub fn load_stack_shader_overrides(
    content: &Content,
    slots: Vec<ShaderSlotSpec>,
) -> ShaderLoadOutcome {
    let mut registry = ShaderRegistry::new();
    let limits = ShaderLimits::default();
    let slot_ids: Vec<String> = slots.iter().map(|s| s.slot_id.clone()).collect();
    for spec in slots {
        registry.register_slot(spec);
    }
    let (loaded, load_errors) = read_stack_shader_sources(content, &slot_ids);
    for shader in loaded {
        let _ = registry.apply_override(&shader.slot_id, shader.owner, shader.wgsl, &limits);
    }
    ShaderLoadOutcome {
        registry,
        load_errors,
    }
}
