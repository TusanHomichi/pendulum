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

/// Customizable gamepad button bindings.
///
/// `"Auto"` on `confirm` and `cancel` preserves layout-aware defaults
/// (East/South on Nintendo pads; South/East on Xbox, PlayStation, and handheld
/// pads). Any canonical button name (`"South"`, `"East"`, `"West"`, `"North"`,
/// `"LeftTrigger"`, `"RightTrigger"`, `"LeftTrigger2"`, `"RightTrigger2"`,
/// `"Select"`, `"Start"`, `"LeftThumb"`, `"RightThumb"`) overrides the default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GamepadBindings {
    #[serde(default = "default_gamepad_auto")]
    pub confirm: String,
    #[serde(default = "default_gamepad_auto")]
    pub cancel: String,
    #[serde(default = "default_gamepad_menu")]
    pub menu: String,
    #[serde(default = "default_gamepad_settings")]
    pub settings: String,
    #[serde(default = "default_gamepad_turbo")]
    pub turbo: String,
    #[serde(default = "default_gamepad_tab_prev")]
    pub tab_prev: String,
    #[serde(default = "default_gamepad_tab_next")]
    pub tab_next: String,
    #[serde(default = "default_gamepad_launcher")]
    pub launcher: String,
}

impl Default for GamepadBindings {
    fn default() -> Self {
        Self {
            confirm: default_gamepad_auto(),
            cancel: default_gamepad_auto(),
            menu: default_gamepad_menu(),
            settings: default_gamepad_settings(),
            turbo: default_gamepad_turbo(),
            tab_prev: default_gamepad_tab_prev(),
            tab_next: default_gamepad_tab_next(),
            launcher: default_gamepad_launcher(),
        }
    }
}

/// Logical keyboard/gamepad bindings and prompt glyph style.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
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
    #[serde(default = "default_move_up")]
    pub move_up: String,
    #[serde(default = "default_move_down")]
    pub move_down: String,
    #[serde(default = "default_move_left")]
    pub move_left: String,
    #[serde(default = "default_move_right")]
    pub move_right: String,
    #[serde(default = "default_turbo_key")]
    pub turbo: String,
    #[serde(default)]
    pub gamepad: GamepadBindings,
}

fn deserialize_present_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    String::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct RawInputBindings {
    #[serde(default)]
    glyphs: ControllerGlyphs,
    #[serde(default = "default_confirm")]
    confirm: String,
    #[serde(default = "default_cancel")]
    cancel: String,
    #[serde(default = "default_menu")]
    menu: String,
    #[serde(default = "default_settings")]
    settings: String,
    #[serde(default, deserialize_with = "deserialize_present_string")]
    move_up: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present_string")]
    move_down: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present_string")]
    move_left: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present_string")]
    move_right: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present_string")]
    turbo: Option<String>,
    #[serde(default)]
    gamepad: GamepadBindings,
}

fn pick_unclaimed_key(claimed: &mut Vec<String>, candidates: &[&str]) -> String {
    for &candidate in candidates {
        if !claimed
            .iter()
            .any(|k| k.trim().eq_ignore_ascii_case(candidate.trim()))
        {
            claimed.push(candidate.to_string());
            return candidate.to_string();
        }
    }
    let fallback = candidates[0].to_string();
    claimed.push(fallback.clone());
    fallback
}

impl<'de> Deserialize<'de> for InputBindings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawInputBindings::deserialize(deserializer)?;
        let mut claimed = vec![
            raw.confirm.clone(),
            raw.cancel.clone(),
            raw.menu.clone(),
            raw.settings.clone(),
        ];
        for explicit in [
            raw.move_up.as_ref(),
            raw.move_down.as_ref(),
            raw.move_left.as_ref(),
            raw.move_right.as_ref(),
            raw.turbo.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            claimed.push(explicit.clone());
        }

        let move_up = raw.move_up.unwrap_or_else(|| {
            pick_unclaimed_key(
                &mut claimed,
                &["ArrowUp", "KeyW", "KeyI", "Digit8", "KeyU", "KeyO"],
            )
        });
        let move_down = raw.move_down.unwrap_or_else(|| {
            pick_unclaimed_key(
                &mut claimed,
                &["ArrowDown", "KeyS", "KeyK", "Digit2", "KeyN", "KeyH"],
            )
        });
        let move_left = raw.move_left.unwrap_or_else(|| {
            pick_unclaimed_key(
                &mut claimed,
                &["ArrowLeft", "KeyA", "KeyJ", "Digit4", "KeyB", "KeyG"],
            )
        });
        let move_right = raw.move_right.unwrap_or_else(|| {
            pick_unclaimed_key(
                &mut claimed,
                &["ArrowRight", "KeyD", "KeyL", "Digit6", "KeyV", "KeyP"],
            )
        });
        let turbo = raw.turbo.unwrap_or_else(|| {
            pick_unclaimed_key(
                &mut claimed,
                &[
                    "F4", "KeyT", "F7", "F8", "F9", "F10", "F11", "F12", "Digit0",
                ],
            )
        });

        Ok(Self {
            glyphs: raw.glyphs,
            confirm: raw.confirm,
            cancel: raw.cancel,
            menu: raw.menu,
            settings: raw.settings,
            move_up,
            move_down,
            move_left,
            move_right,
            turbo,
            gamepad: raw.gamepad,
        })
    }
}

impl Default for InputBindings {
    fn default() -> Self {
        Self {
            glyphs: ControllerGlyphs::default(),
            confirm: default_confirm(),
            cancel: default_cancel(),
            menu: default_menu(),
            settings: default_settings(),
            move_up: default_move_up(),
            move_down: default_move_down(),
            move_left: default_move_left(),
            move_right: default_move_right(),
            turbo: default_turbo_key(),
            gamepad: GamepadBindings::default(),
        }
    }
}

/// Pendulum's block (`"game"`) of the shared `settings.json`. The mod list
/// beside it (`"mods"`) and the file's version, migration and fail-closed
/// persistence are reborn-kit's (`kit-settings`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlayerSettings {
    #[serde(default)]
    pub graphics: GraphicsSettings,
    #[serde(default)]
    pub audio: AudioSettings,
    #[serde(default)]
    pub gameplay: GameplaySettings,
    #[serde(default)]
    pub input: InputBindings,
    /// Pack folders outside the packs directory that the mod list may name
    /// (packs mounted with `--pack` from elsewhere), so they are found again
    /// at the next launch. Load order is the mod list's alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_pack_dirs: Vec<String>,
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

fn default_move_up() -> String {
    "ArrowUp".to_string()
}

fn default_move_down() -> String {
    "ArrowDown".to_string()
}

fn default_move_left() -> String {
    "ArrowLeft".to_string()
}

fn default_move_right() -> String {
    "ArrowRight".to_string()
}

fn default_turbo_key() -> String {
    "F4".to_string()
}

fn default_gamepad_auto() -> String {
    "Auto".to_string()
}

fn default_gamepad_menu() -> String {
    "North".to_string()
}

fn default_gamepad_settings() -> String {
    "Start".to_string()
}

fn default_gamepad_turbo() -> String {
    "RightTrigger2".to_string()
}

fn default_gamepad_tab_prev() -> String {
    "LeftTrigger".to_string()
}

fn default_gamepad_tab_next() -> String {
    "RightTrigger".to_string()
}

fn default_gamepad_launcher() -> String {
    "Select".to_string()
}
