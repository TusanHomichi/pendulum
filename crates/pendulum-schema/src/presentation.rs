//! Pack-authored presentation documents (`themes/*.json` and `audio_cues/*.json`,
//! or overlays under `patches/themes/*.json` and `patches/audio_cues/*.json`).
//!
//! Both families are marked `presentation_only` in Pendulum's [`kit_pack::content::ContentSpec`],
//! so packs that only add or patch themes, audio cues, shaders, or art assets
//! preserve `SaveScope::Vanilla`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Declarative, patch-composable UI theme document (`themes/<name>.json`).
///
/// Color values must be strict `#RRGGBB` or `#RRGGBBAA` hex strings; validation
/// enforces [`kit_ui::ThemeSpec::validate`]. Overrides apply exclusively to
/// `UiTrustZone::Moddable` UI — protected recovery, launcher, and mod-manager
/// overlays always use immutable `UiTrustZone::TrustedOverlay` palettes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThemeFileDef {
    /// Named color tokens (`<token>` -> `#RRGGBB` or `#RRGGBBAA`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub colors: BTreeMap<String, String>,
    /// Named spacing metrics in logical pixels (`0..=1024`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub spacing: BTreeMap<String, u16>,
    /// Named border widths/radii in logical pixels (`0..=1024`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub borders: BTreeMap<String, u16>,
    /// Named moddable UI font asset stems (e.g. `"fonts/pixel_alt"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fonts: BTreeMap<String, String>,
}

/// Logical audio mixing bus matching `kit_ui::AudioBus`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AudioCueBusDef {
    Music,
    Sfx,
    Voice,
    Ambient,
    Ui,
}

const fn default_cue_volume_pct() -> u16 {
    100
}

/// One logical audio cue routing rule matching `kit_ui::AudioCueSpec`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AudioCueDef {
    /// Target mixing bus.
    pub bus: AudioCueBusDef,
    /// Primary logical asset stem without extension (e.g. `"audio/sfx/confirm"`).
    pub asset_stem: String,
    /// Gain percentage (`100` = unity gain, `0` = muted, max `200`).
    #[serde(default = "default_cue_volume_pct")]
    pub volume_pct: u16,
    /// Pitch shift in cents (`-1200..=1200`).
    #[serde(default)]
    pub pitch_cents: i16,
    /// Whether playback loops.
    #[serde(default)]
    pub looping: bool,
    /// Optional fallback asset stem if `asset_stem` is absent from mounted packs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_stem: Option<String>,
}

/// Declarative logical audio cue routing document (`audio_cues/<name>.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AudioCuesFileDef {
    /// Logical cue map keyed by cue identifier (e.g. `"bgm.title"`, `"sfx.confirm"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cues: BTreeMap<String, AudioCueDef>,
}
