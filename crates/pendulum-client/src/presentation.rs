//! Bevy client adapter for Phase 4 (`kit-ui` + `kit-bevy-shell::presentation`):
//! mounts [`ThemePalette`] (with strict [`UiTrustZone::TrustedOverlay`]
//! isolation for recovery/launcher/mod-manager screens) and [`ShaderOverrides`]
//! (with fail-closed fallback to Pendulum's built-in WGSL shaders).

use bevy::prelude::*;
use kit_bevy_shell::presentation::{ShaderOverrides, ThemePalette};
use kit_pack::source::RelPath;
use kit_ui::{Rgba8, ShaderLimits, ThemeLimits, ThemeSpec, UiTrustZone};
use pendulum_core::{
    ContentStack, SHADER_SLOT_BATTLE_EFFECT, SHADER_SLOT_POST_CRT, WorldSim, pendulum_shader_slots,
};

use crate::world::SimResource;

/// Built-in Pendulum CRT post-process WGSL source embedded in the binary.
pub const BUILTIN_POST_CRT_WGSL: &str = include_str!("crt_post.wgsl");

/// Immutable built-in theme used by protected [`UiTrustZone::TrustedOverlay`]
/// surfaces (recovery notices, ROM launcher, mod manager, and fatal-error
/// overlays). Mods can never override these colors or fonts.
#[must_use]
pub fn trusted_overlay_theme() -> ThemeSpec {
    let mut theme = ThemeSpec::default();
    theme
        .colors
        .insert("overlay.backdrop".to_owned(), Rgba8::new(10, 14, 24, 245));
    theme
        .colors
        .insert("overlay.border".to_owned(), Rgba8::new(235, 224, 189, 255));
    theme
        .colors
        .insert("overlay.panel_bg".to_owned(), Rgba8::new(18, 28, 56, 250));
    theme
        .colors
        .insert("overlay.header".to_owned(), Rgba8::new(250, 219, 117, 255));
    theme
        .colors
        .insert("overlay.text".to_owned(), Rgba8::new(245, 247, 252, 255));
    theme
        .colors
        .insert("overlay.danger".to_owned(), Rgba8::new(240, 97, 92, 255));
    theme.spacing.insert("overlay.padding".to_owned(), 16);
    theme.borders.insert("overlay.frame".to_owned(), 2);
    theme
}

/// Default moddable SNES JRPG window chrome palette for [`UiTrustZone::Moddable`]
/// gameplay UI (HUD, dialogue, menus, battle windows).
#[must_use]
pub fn default_moddable_theme() -> ThemeSpec {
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

/// Builds a Bevy [`ThemePalette`] resource for `sim`, applying validated
/// pack theme overrides strictly to [`UiTrustZone::Moddable`] while keeping
/// [`UiTrustZone::TrustedOverlay`] immutable.
#[must_use]
pub fn build_theme_palette(sim: &WorldSim) -> ThemePalette {
    let mut palette = ThemePalette::new(trusted_overlay_theme(), default_moddable_theme());
    let overlay = &sim.db().presentation.theme;
    if !overlay.colors.is_empty()
        || !overlay.spacing.is_empty()
        || !overlay.borders.is_empty()
        || !overlay.fonts.is_empty()
    {
        let _ = palette.apply_mod_overlay(overlay, &ThemeLimits::default());
    }
    palette
}

/// Builds a Bevy [`ShaderOverrides`] resource populated with Pendulum's
/// built-in shader slots (`"post.crt"` and `"battle.effect"`) and validates any
/// pack `shaders/<slot>.wgsl` overrides with fail-closed fallback + diagnostics.
#[must_use]
pub fn build_shader_overrides(stack: &ContentStack) -> ShaderOverrides {
    let mut overrides = ShaderOverrides::new();
    let slots = pendulum_shader_slots(BUILTIN_POST_CRT_WGSL);
    let slot_ids: Vec<String> = slots.iter().map(|s| s.slot_id.clone()).collect();
    for spec in slots {
        overrides.register_slot(spec);
    }
    let limits = ShaderLimits::default();
    let content = stack.content();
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
        let _ = overrides.apply_override(&slot_id, owner, wgsl_source, &limits);
    }
    overrides
}

/// Resolves a UI color token from `palette` respecting `zone` trust boundaries.
#[must_use]
pub fn resolve_ui_color(
    palette: &ThemePalette,
    zone: UiTrustZone,
    token: &str,
    fallback: Color,
) -> Color {
    palette.color(zone, token, fallback)
}

#[derive(Resource, Debug, Default)]
struct PresentationSyncState {
    last_pack_generation: u64,
}

/// Refreshes [`ThemePalette`] and [`ShaderOverrides`] whenever the mounted pack
/// stack changes (mod-manager apply or dev hot reload).
fn sync_presentation_on_pack_swap(
    sim_res: Res<SimResource>,
    mut sync_state: ResMut<PresentationSyncState>,
    mut palette: ResMut<ThemePalette>,
    mut shaders: ResMut<ShaderOverrides>,
) {
    if sync_state.last_pack_generation == sim_res.pack_generation {
        return;
    }
    sync_state.last_pack_generation = sim_res.pack_generation;
    *palette = build_theme_palette(&sim_res.sim);
    *shaders = build_shader_overrides(&sim_res.stack);
}

pub fn plugin(app: &mut App) {
    app.init_resource::<PresentationSyncState>()
        .add_systems(Update, sync_presentation_on_pack_swap);
}

/// Returns the registered built-in shader slot IDs exposed to packs.
#[must_use]
pub const fn builtin_shader_slot_ids() -> &'static [&'static str] {
    &[SHADER_SLOT_POST_CRT, SHADER_SLOT_BATTLE_EFFECT]
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use kit_bevy_shell::presentation::rgba8_to_color;
    use kit_pack::saves::SaveScope;
    use serde_json::json;

    use super::*;

    struct TempOverlay(PathBuf);

    impl TempOverlay {
        fn new(id: &str, files: &[(&str, &str)]) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "pendulum-client-pres-{id}-{}-{nanos}",
                std::process::id()
            ));
            let manifest = json!({
                "schema_version": 1,
                "id": id,
                "name": id,
                "version": "0.1.0",
                "kind": "overlay",
                "requires": { "sandbox": "*" }
            });
            write(&dir.join("mod.json"), &manifest.to_string());
            for (rel, body) in files {
                write(&dir.join(rel), body);
            }
            Self(dir)
        }
    }

    impl Drop for TempOverlay {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, body).expect("write");
    }

    fn sandbox_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox")
    }

    #[test]
    fn theme_palette_isolates_trusted_overlay_and_shader_overrides_fall_back_fail_closed() {
        let valid_battle_wgsl = "@fragment fn fs_main(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> { return color * 0.5; }";
        let bad_post_wgsl = "@compute fn cs_main() {} @fragment fn fragment() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }";
        let theme_json = json!({
            "colors": {
                "panel.inner_bg": "#aa1122",
                "overlay.panel_bg": "#ff0000"
            },
            "fonts": {
                "body": "fonts/custom_pixel"
            }
        });
        let overlay = TempOverlay::new(
            "theme_and_shaders",
            &[
                ("patches/themes/dark.json", &theme_json.to_string()),
                ("assets/shaders/battle.effect.wgsl", valid_battle_wgsl),
                ("assets/shaders/post.crt.wgsl", bad_post_wgsl),
            ],
        );

        let stack = ContentStack::mount([sandbox_dir(), overlay.0.clone()]).expect("mount");
        // Pure theme + shader overlay is art-only (note: sandbox root itself is non-Base,
        // so check `art_only` list includes `theme_and_shaders`!).
        let plan = stack.save_plan();
        assert!(
            plan.art_only
                .iter()
                .any(|id| id.as_str() == "theme_and_shaders"),
            "expected theme_and_shaders in art_only, got {plan:?}"
        );
        assert!(matches!(plan.scope, SaveScope::Profile { .. }));

        let db = stack.load_database().expect("load db");
        let sim = stack.boot_world_sim(db).expect("boot sim");

        // 1. ThemePalette applies mod overlay to Moddable ONLY; TrustedOverlay stays immutable.
        let palette = build_theme_palette(&sim);
        assert_eq!(
            resolve_ui_color(
                &palette,
                UiTrustZone::Moddable,
                "panel.inner_bg",
                Color::BLACK
            ),
            rgba8_to_color(Rgba8::new(0xaa, 0x11, 0x22, 255))
        );
        assert_eq!(
            resolve_ui_color(
                &palette,
                UiTrustZone::TrustedOverlay,
                "overlay.panel_bg",
                Color::BLACK
            ),
            rgba8_to_color(Rgba8::new(18, 28, 56, 250))
        );
        assert_eq!(
            palette.moddable_font_stem("body"),
            Some("fonts/custom_pixel")
        );

        // 2. ShaderOverrides activates valid battle.effect.wgsl and falls back fail-closed on bad post.crt.wgsl.
        let shaders = build_shader_overrides(&stack);
        let battle_shader = shaders.resolve(SHADER_SLOT_BATTLE_EFFECT).unwrap();
        assert_eq!(battle_shader.wgsl, valid_battle_wgsl);
        assert_eq!(
            battle_shader.owner.map(|o| o.as_str()),
            Some("theme_and_shaders")
        );
        assert!(!battle_shader.used_fallback);

        let crt_shader = shaders.resolve(SHADER_SLOT_POST_CRT).unwrap();
        assert_eq!(crt_shader.wgsl, BUILTIN_POST_CRT_WGSL);
        assert!(crt_shader.owner.is_none());
        assert!(crt_shader.used_fallback);
        assert_eq!(shaders.diagnostics().len(), 1);
        assert_eq!(shaders.diagnostics()[0].slot_id, SHADER_SLOT_POST_CRT);
        assert_eq!(shaders.diagnostics()[0].owner.as_str(), "theme_and_shaders");
    }
}
