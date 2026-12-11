use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Display aspect ratio and pixel-aspect policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AspectMode {
    /// Classic 4:3 (256x224) with 1:1 square pixels.
    FourByThreeSquare,
    /// Classic 4:3 stretched to authentic SNES 8:7 CRT pixel aspect ratio.
    FourByThreeSnesCrt,
    /// Native viewport aspect ratio (16:9 / 16:10 / ultrawide) with smart room pillarboxing.
    #[default]
    Widescreen,
}

impl AspectMode {
    pub const fn next(self) -> Self {
        match self {
            Self::FourByThreeSquare => Self::FourByThreeSnesCrt,
            Self::FourByThreeSnesCrt => Self::Widescreen,
            Self::Widescreen => Self::FourByThreeSquare,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::FourByThreeSquare => "4:3 Square (1:1 PAR)",
            Self::FourByThreeSnesCrt => "4:3 SNES CRT (8:7 PAR)",
            Self::Widescreen => "Widescreen (Smart Clamp)",
        }
    }
}

/// Upscaling filter for the offscreen logical scene.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScalingFilter {
    /// Exact integer scaling with clean black borders as needed.
    Integer,
    /// Pixel-aware sharp bilinear scaling with minimal scroll shimmer.
    #[default]
    SharpBilinear,
}

impl ScalingFilter {
    pub const fn next(self) -> Self {
        match self {
            Self::Integer => Self::SharpBilinear,
            Self::SharpBilinear => Self::Integer,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Integer => "Integer Sharp",
            Self::SharpBilinear => "Sharp-Bilinear",
        }
    }
}

/// Post-processing display shader preset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShaderPreset {
    #[default]
    CrispRaw,
    CrtSubtle,
    CrtClassic,
}

impl ShaderPreset {
    pub const fn next(self) -> Self {
        match self {
            Self::CrispRaw => Self::CrtSubtle,
            Self::CrtSubtle => Self::CrtClassic,
            Self::CrtClassic => Self::CrispRaw,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::CrispRaw => "Crisp Raw",
            Self::CrtSubtle => "CRT Subtle",
            Self::CrtClassic => "CRT Classic",
        }
    }
}

/// Presentation frame pacing over the deterministic 60Hz core simulation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FramePacing {
    /// Purist 60Hz pixel-snapped camera and sprite motion.
    Snapped60Hz,
    /// Smooth sub-pixel interpolation for 120Hz+ / variable refresh displays.
    #[default]
    Interpolated,
}

impl FramePacing {
    pub const fn next(self) -> Self {
        match self {
            Self::Snapped60Hz => Self::Interpolated,
            Self::Interpolated => Self::Snapped60Hz,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Snapped60Hz => "60Hz Pixel-Snapped",
            Self::Interpolated => "Smooth Interpolated",
        }
    }
}

/// UI and dialogue typography style.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FontStyle {
    ClassicPixel,
    #[default]
    ModernHd,
}

impl FontStyle {
    pub const fn next(self) -> Self {
        match self {
            Self::ClassicPixel => Self::ModernHd,
            Self::ModernHd => Self::ClassicPixel,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ClassicPixel => "Classic Pixel",
            Self::ModernHd => "Crisp Modern HD",
        }
    }
}

/// Audio backend preference for music and SFX.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioSource {
    /// Prefer authentic SPC700/S-DSP playback extracted from ROM.
    AuthenticSpc,
    /// Prefer OGG/FLAC/WAV overrides from mounted packs when present.
    #[default]
    ModOverride,
}

impl AudioSource {
    pub const fn next(self) -> Self {
        match self {
            Self::AuthenticSpc => Self::ModOverride,
            Self::ModOverride => Self::AuthenticSpc,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::AuthenticSpc => "Authentic SPC700",
            Self::ModOverride => "Mod / Orchestrated",
        }
    }
}

/// Prompt icons displayed for controller actions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ControllerGlyphs {
    #[default]
    Auto,
    Xbox,
    PlayStation,
    Nintendo,
    Handheld,
    Keyboard,
}

impl ControllerGlyphs {
    pub const fn next(self) -> Self {
        match self {
            Self::Auto => Self::Xbox,
            Self::Xbox => Self::PlayStation,
            Self::PlayStation => Self::Nintendo,
            Self::Nintendo => Self::Handheld,
            Self::Handheld => Self::Keyboard,
            Self::Keyboard => Self::Auto,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Xbox => "Xbox",
            Self::PlayStation => "PlayStation",
            Self::Nintendo => "Nintendo",
            Self::Handheld => "Handheld",
            Self::Keyboard => "Keyboard",
        }
    }
}

/// Graphics and display presentation preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GraphicsSettings {
    #[serde(default)]
    pub aspect_mode: AspectMode,
    #[serde(default)]
    pub scaling: ScalingFilter,
    #[serde(default)]
    pub shader: ShaderPreset,
    #[serde(default)]
    pub frame_pacing: FramePacing,
    #[serde(default)]
    pub font_style: FontStyle,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default = "default_true")]
    pub vsync: bool,
}

impl Default for GraphicsSettings {
    fn default() -> Self {
        Self {
            aspect_mode: AspectMode::default(),
            scaling: ScalingFilter::default(),
            shader: ShaderPreset::default(),
            frame_pacing: FramePacing::default(),
            font_style: FontStyle::default(),
            fullscreen: false,
            vsync: true,
        }
    }
}

/// Audio volume levels (`0..=100`) and playback source selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AudioSettings {
    #[serde(default)]
    pub source: AudioSource,
    #[serde(default = "default_volume")]
    pub master_volume: u8,
    #[serde(default = "default_volume")]
    pub music_volume: u8,
    #[serde(default = "default_volume")]
    pub sfx_volume: u8,
    #[serde(default = "default_volume")]
    pub ambient_volume: u8,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            source: AudioSource::default(),
            master_volume: default_volume(),
            music_volume: default_volume(),
            sfx_volume: default_volume(),
            ambient_volume: default_volume(),
        }
    }
}

/// Quality-of-life gameplay preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GameplaySettings {
    /// Characters revealed per tick (`0` means instant text).
    #[serde(default = "default_text_speed")]
    pub text_speed: u8,
    /// Active vs. Wait ATB combat timing.
    #[serde(default)]
    pub wait_mode_atb: bool,
    /// Optional turbo multiplier (`2..=4`).
    #[serde(default = "default_turbo")]
    pub turbo_multiplier: u8,
}

impl Default for GameplaySettings {
    fn default() -> Self {
        Self {
            text_speed: default_text_speed(),
            wait_mode_atb: false,
            turbo_multiplier: default_turbo(),
        }
    }
}

/// Logical keybindings and prompt glyph style.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InputBindings {
    #[serde(default)]
    pub glyphs: ControllerGlyphs,
    #[serde(default = "default_confirm")]
    pub confirm: String,
    #[serde(default = "default_cancel")]
    pub cancel: String,
    #[serde(default = "default_menu")]
    pub menu: String,
    #[serde(default = "default_settings")]
    pub settings: String,
}

impl Default for InputBindings {
    fn default() -> Self {
        Self {
            glyphs: ControllerGlyphs::default(),
            confirm: default_confirm(),
            cancel: default_cancel(),
            menu: default_menu(),
            settings: default_settings(),
        }
    }
}

/// Newest `settings.json` layout this build reads and writes. A file with a higher
/// `version` came from a newer build and must not be rewritten by this one.
pub const PLAYER_SETTINGS_VERSION: u32 = 1;

/// Root player configuration persisted to `settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlayerSettings {
    #[serde(default = "default_settings_version")]
    pub version: u32,
    #[serde(default)]
    pub graphics: GraphicsSettings,
    #[serde(default)]
    pub audio: AudioSettings,
    #[serde(default)]
    pub gameplay: GameplaySettings,
    #[serde(default)]
    pub input: InputBindings,
    /// Ordered list of active pack directories or pack IDs (earliest = lowest priority).
    #[serde(default = "default_pack_order")]
    pub pack_order: Vec<String>,
}

impl Default for PlayerSettings {
    fn default() -> Self {
        Self {
            version: default_settings_version(),
            graphics: GraphicsSettings::default(),
            audio: AudioSettings::default(),
            gameplay: GameplaySettings::default(),
            input: InputBindings::default(),
            pack_order: default_pack_order(),
        }
    }
}

const fn default_true() -> bool {
    true
}

const fn default_volume() -> u8 {
    80
}

const fn default_text_speed() -> u8 {
    2
}

const fn default_turbo() -> u8 {
    2
}

const fn default_settings_version() -> u32 {
    PLAYER_SETTINGS_VERSION
}

fn default_confirm() -> String {
    "KeyZ".to_string()
}

fn default_cancel() -> String {
    "KeyX".to_string()
}

fn default_menu() -> String {
    "KeyC".to_string()
}

fn default_settings() -> String {
    "Escape".to_string()
}

fn default_pack_order() -> Vec<String> {
    vec!["sandbox".to_string()]
}
