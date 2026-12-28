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
use kit_pack::report::KitPackErrorKind;
use kit_pack::source::RelPath;
use kit_ui::{
    AudioBus, AudioCueLimits, AudioCueSpec, AudioCueTable, ResolvedAudioCue, Rgba8, ShaderLimits,
    ShaderRegistry, ShaderSlotSpec, ShaderStage, ThemeLimits, ThemeSpec,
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

/// Composed, validated presentation overrides for one mounted pack stack.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompiledPresentation {
    /// Merged, validated `kit-ui` theme overrides for `UiTrustZone::Moddable` UI.
    pub theme: ThemeSpec,
    /// Merged, validated `kit-ui` logical audio cue routing table.
    pub audio_cues: AudioCueTable,
    /// Per-token owning pack IDs for theme tokens (`"color:<k>"`, `"spacing:<k>"`, etc.).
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
/// `audio_cues/*.json` documents in `content`.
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

    for (doc_name, theme_file) in docs {
        for (key, raw_hex) in &theme_file.colors {
            let layer = slot_owning_layer(content, &doc_name, "colors", key);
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

    for (resource, winner) in classified.winners {
        let (entry, _, layer) = &entries[winner.claim_index];
        let owner_id = content
            .packs
            .get(*layer)
            .map_or("unknown", |p| p.id.as_str())
            .to_owned();
        out.theme_owners.insert(resource, owner_id);
        match entry {
            ThemeEntry::Color(k, v) => {
                out.theme.colors.insert(k.clone(), *v);
            }
            ThemeEntry::Spacing(k, v) => {
                out.theme.spacing.insert(k.clone(), *v);
            }
            ThemeEntry::Border(k, v) => {
                out.theme.borders.insert(k.clone(), *v);
            }
            ThemeEntry::Font(k, v) => {
                out.theme.fonts.insert(k.clone(), v.clone());
            }
        }
    }

    if let Err(errs) = out.theme.validate(&ThemeLimits::default()) {
        for err in errs {
            issues.push(PresentationIssue {
                code: "vfs.theme",
                doc: None,
                layer: None,
                message: err.to_string(),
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
    let mut specs: Vec<(String, AudioCueSpec, usize)> = Vec::new();

    for (doc_name, cues_file) in docs {
        for (cue_id, def) in &cues_file.cues {
            let layer = slot_owning_layer(content, &doc_name, "cues", cue_id);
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
            specs.push((cue_id.clone(), spec, layer));
        }
    }

    let classified = content.classify_semantic_resources(&claims);
    collect_semantic_errors("vfs.audio_cues", content, classified.errors, issues);

    for (_, winner) in classified.winners {
        let (cue_id, spec, layer) = &specs[winner.claim_index];
        let owner_id = content
            .packs
            .get(*layer)
            .map_or("unknown", |p| p.id.as_str())
            .to_owned();
        out.audio_cue_owners.insert(cue_id.clone(), owner_id);
        out.audio_cues.cues.insert(cue_id.clone(), spec.clone());
    }

    if let Err(errs) = out.audio_cues.validate(&AudioCueLimits::default()) {
        for err in errs {
            issues.push(PresentationIssue {
                code: "vfs.audio_cues",
                doc: None,
                layer: None,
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

/// Loads and statically validates pack `shaders/<slot_id>.wgsl` asset overrides
/// against `slots`, falling back fail-closed to each slot's built-in WGSL and
/// recording structured [`kit_ui::ShaderDiagnostic`]s for rejected overrides.
#[must_use]
pub fn load_stack_shader_overrides(
    content: &Content,
    slots: Vec<ShaderSlotSpec>,
) -> ShaderRegistry {
    let mut registry = ShaderRegistry::new();
    let limits = ShaderLimits::default();
    let slot_ids: Vec<String> = slots.iter().map(|s| s.slot_id.clone()).collect();
    for spec in slots {
        registry.register_slot(spec);
    }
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
        let wgsl_source = match asset.read() {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(_) => "\0invalid utf-8".to_owned(),
            },
            Err(_) => "\0unreadable shader file".to_owned(),
        };
        let _ = registry.apply_override(&slot_id, owner, wgsl_source, &limits);
    }
    registry
}
