//! Bevy client adapter for Phase 4 (`kit-ui` + `kit-bevy-shell::presentation`):
//! mounts [`ThemePalette`] (with strict [`UiTrustZone::TrustedOverlay`]
//! isolation for recovery/launcher/mod-manager screens), syncs live
//! [`UiTrustZone::Moddable`] SNES window chrome, and builds [`ShaderOverrides`]
//! backed by single-pass bounded reads, real I/O/UTF-8 diagnostics, and full
//! `naga` WGSL parse + semantic validation with fail-closed fallback.

use std::collections::BTreeMap;

use bevy::prelude::*;
use bevy::shader::{Shader, ValidateShader};
use kit_bevy_shell::presentation::{ShaderOverrides, ThemePalette};
use kit_ui::{Rgba8, ShaderLimits, ThemeLimits, ThemeSpec, UiTrustZone};
use pendulum_core::{
    ContentStack, SHADER_SLOT_BATTLE_EFFECT, SHADER_SLOT_POST_CRT, ShaderLoadError, WorldSim,
    pendulum_default_moddable_theme, pendulum_shader_slots, read_stack_shader_sources,
};

use crate::snes_chrome::{
    BATTLE_INNER_BG, INNER_BG, INNER_BORDER, ModdableChromeInner, ModdableChromeOuter, OUTER_BG,
    OUTER_BORDER,
};
use crate::world::SimResource;

/// Built-in Pendulum CRT post-process WGSL source embedded in the binary.
pub const BUILTIN_POST_CRT_WGSL: &str = include_str!("crt_post.wgsl");

/// Builds a Bevy [`Shader`] from untrusted pack-supplied WGSL with
/// [`ValidateShader::Enabled`] explicitly forced on so `wgpu`/`naga` always
/// validates pack shaders before GPU pipeline creation.
#[must_use]
pub fn build_validated_pack_shader(wgsl: &str, asset_path: &str) -> Shader {
    let mut shader = Shader::from_wgsl(wgsl.to_owned(), asset_path.to_owned());
    shader.validate_shader = ValidateShader::Enabled;
    shader
}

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
/// gameplay UI (shared with `pendulum-core` validation).
#[must_use]
pub fn default_moddable_theme() -> ThemeSpec {
    pendulum_default_moddable_theme()
}

/// Builds a Bevy [`ThemePalette`] resource for `sim`, applying validated
/// pack theme overrides strictly to [`UiTrustZone::Moddable`] while keeping
/// [`UiTrustZone::TrustedOverlay`] immutable.
#[must_use]
pub fn build_theme_palette(sim: &WorldSim) -> ThemePalette {
    let mut palette = ThemePalette::new(trusted_overlay_theme(), default_moddable_theme());
    let overlay = &sim.db().presentation.theme;
    let has_overrides = !overlay.colors.is_empty()
        || !overlay.spacing.is_empty()
        || !overlay.borders.is_empty()
        || !overlay.fonts.is_empty();
    if has_overrides && let Err(errs) = palette.apply_mod_overlay(overlay, &ThemeLimits::default())
    {
        for err in errs {
            warn!("rejected moddable theme overlay; keeping default theme: {err}");
        }
    }
    palette
}

/// Real I/O, size-cap, or UTF-8 shader loading failures surfaced alongside
/// [`ShaderOverrides::diagnostics`].
#[derive(Resource, Debug, Default, Clone)]
pub struct ShaderLoadDiagnostics {
    pub errors: Vec<ShaderLoadError>,
}

/// Runs full `naga` WGSL front-end parsing, semantic validation
/// (`naga::valid::Validator`), fragment entry-point return-type checking
/// (`vec4<f32>` at `@location(0)`), and slot binding-interface verification so
/// shaders referencing unavailable `@group`/`@binding` slots fail closed before
/// touching the GPU pipeline.
fn validate_wgsl_with_naga(
    slot_id: &str,
    wgsl: &str,
    expected_fragment_entry: &str,
) -> Result<(), String> {
    let module = naga::front::wgsl::parse_str(wgsl).map_err(|err| err.emit_to_string(wgsl))?;
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    );
    validator
        .validate(&module)
        .map_err(|err| err.emit_to_string(wgsl))?;

    // 1. Verify expected fragment entry point exists and outputs `@location(0) vec4<f32>`.
    let Some(ep) = module
        .entry_points
        .iter()
        .find(|ep| ep.stage == naga::ShaderStage::Fragment && ep.name == expected_fragment_entry)
    else {
        return Err(format!(
            "WGSL module is missing fragment entry point `{expected_fragment_entry}`"
        ));
    };
    verify_fragment_output_vec4_f32(&module, &ep.function)?;

    // 2. Verify all declared `@group`/`@binding` globals fit this slot's pipeline layout.
    for (_, global) in module.global_variables.iter() {
        if let Some(binding) = &global.binding {
            let allowed = match slot_id {
                SHADER_SLOT_POST_CRT => {
                    binding.group <= 1 || (binding.group == 2 && binding.binding <= 2)
                }
                SHADER_SLOT_BATTLE_EFFECT => binding.group <= 1,
                _ => false,
            };
            if !allowed {
                return Err(format!(
                    "shader slot `{slot_id}` does not expose @group({}) @binding({})",
                    binding.group, binding.binding
                ));
            }
        }
    }
    Ok(())
}

fn is_vec4_f32(module: &naga::Module, ty_handle: naga::Handle<naga::Type>) -> bool {
    matches!(
        module.types[ty_handle].inner,
        naga::TypeInner::Vector {
            size: naga::VectorSize::Quad,
            scalar: naga::Scalar::F32,
        }
    )
}

fn verify_fragment_output_vec4_f32(
    module: &naga::Module,
    func: &naga::Function,
) -> Result<(), String> {
    let Some(result) = &func.result else {
        return Err(
            "fragment entry point must return a vec4<f32> color at @location(0)".to_owned(),
        );
    };
    if matches!(
        result.binding,
        Some(naga::Binding::Location { location: 0, .. })
    ) && is_vec4_f32(module, result.ty)
    {
        return Ok(());
    }
    if let naga::TypeInner::Struct { members, .. } = &module.types[result.ty].inner {
        let has_loc0_color = members.iter().any(|m| {
            matches!(m.binding, Some(naga::Binding::Location { location: 0, .. }))
                && is_vec4_f32(module, m.ty)
        });
        if has_loc0_color {
            return Ok(());
        }
    }
    Err("fragment entry point must return a vec4<f32> color at @location(0)".to_owned())
}

/// Builds a Bevy [`ShaderOverrides`] resource plus real asset-load errors for
/// Pendulum's built-in shader slots (`"post.crt"` and `"battle.effect"`):
/// 1. Reads each pack `shaders/<slot>.wgsl` ONCE through the bounded
///    `PackSource` (no reopening!), reporting real I/O/size/UTF-8 errors cleanly.
/// 2. Runs `kit-ui` static WGSL validation directly inside `ShaderOverrides`.
/// 3. Runs full `naga` parse + semantic validation + entry-point verification,
///    calling [`ShaderOverrides::mark_compile_failed`] on any error so broken
///    shaders always fall back fail-closed to built-in WGSL.
#[must_use]
pub fn build_shader_overrides_with_diagnostics(
    stack: &ContentStack,
) -> (ShaderOverrides, Vec<ShaderLoadError>) {
    let slots = pendulum_shader_slots(BUILTIN_POST_CRT_WGSL);
    let slot_ids: Vec<String> = slots.iter().map(|s| s.slot_id.clone()).collect();
    let expected_entries: BTreeMap<String, String> = slots
        .iter()
        .map(|s| (s.slot_id.clone(), s.fragment_entry.clone()))
        .collect();

    let mut overrides = ShaderOverrides::new();
    for spec in slots {
        overrides.register_slot(spec);
    }

    let limits = ShaderLimits::default();
    let (loaded_shaders, load_errors) = read_stack_shader_sources(stack.content(), &slot_ids);

    for shader in loaded_shaders {
        if overrides
            .apply_override(
                &shader.slot_id,
                shader.owner.clone(),
                shader.wgsl.clone(),
                &limits,
            )
            .is_ok()
            && let Some(expected_entry) = expected_entries.get(&shader.slot_id)
            && let Err(detail) =
                validate_wgsl_with_naga(&shader.slot_id, &shader.wgsl, expected_entry)
        {
            warn!(
                "shader override `{}` from pack `{}` failed Naga validation; falling back to built-in: {detail}",
                shader.slot_id, shader.owner
            );
            let _ = overrides.mark_compile_failed(&shader.slot_id, detail);
        }
    }

    for err in &load_errors {
        warn!(
            "shader override `{}` ({}) from pack `{}` could not be loaded; falling back to built-in: {}",
            err.slot_id, err.asset_path, err.owner, err.message
        );
    }

    (overrides, load_errors)
}

/// Builds a Bevy [`ShaderOverrides`] resource populated with Pendulum's
/// built-in shader slots (`"post.crt"` and `"battle.effect"`).
#[must_use]
pub fn build_shader_overrides(stack: &ContentStack) -> ShaderOverrides {
    build_shader_overrides_with_diagnostics(stack).0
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
    sim_res: Option<Res<SimResource>>,
    mut sync_state: ResMut<PresentationSyncState>,
    mut palette: ResMut<ThemePalette>,
    mut shaders: ResMut<ShaderOverrides>,
    mut load_diags: ResMut<ShaderLoadDiagnostics>,
) {
    let Some(sim_res) = sim_res else {
        return;
    };
    if sync_state.last_pack_generation == sim_res.pack_generation {
        return;
    }
    sync_state.last_pack_generation = sim_res.pack_generation;
    *palette = build_theme_palette(&sim_res.sim);
    let (next_shaders, next_errors) = build_shader_overrides_with_diagnostics(&sim_res.stack);
    *shaders = next_shaders;
    load_diags.errors = next_errors;
}

type OuterChromeQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut BackgroundColor, &'static mut BorderColor),
    (With<ModdableChromeOuter>, Without<ModdableChromeInner>),
>;
type InnerChromeQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static ModdableChromeInner,
        &'static mut BackgroundColor,
        &'static mut BorderColor,
    ),
    Without<ModdableChromeOuter>,
>;

/// Applies [`UiTrustZone::Moddable`] theme colors from [`ThemePalette`] to all
/// live double-framed SNES gameplay windows (`ModdableChromeOuter` /
/// `ModdableChromeInner`) on startup and whenever packs swap.
fn sync_moddable_chrome_theme(
    palette: Option<Res<ThemePalette>>,
    mut outer_q: OuterChromeQuery,
    mut inner_q: InnerChromeQuery,
) {
    let Some(palette) = palette else {
        return;
    };
    let outer_bg = palette.color(UiTrustZone::Moddable, "panel.outer_bg", OUTER_BG);
    let outer_border = palette.color(UiTrustZone::Moddable, "panel.outer_border", OUTER_BORDER);
    let inner_bg = palette.color(UiTrustZone::Moddable, "panel.inner_bg", INNER_BG);
    let battle_inner_bg = palette.color(
        UiTrustZone::Moddable,
        "panel.battle_inner_bg",
        BATTLE_INNER_BG,
    );
    let inner_border = palette.color(UiTrustZone::Moddable, "panel.inner_border", INNER_BORDER);

    for (mut bg, mut border) in &mut outer_q {
        if bg.0 != outer_bg {
            bg.0 = outer_bg;
        }
        let target_border = BorderColor::all(outer_border);
        if *border != target_border {
            *border = target_border;
        }
    }
    for (chrome, mut bg, mut border) in &mut inner_q {
        let target_bg = if chrome.is_battle {
            battle_inner_bg
        } else {
            inner_bg
        };
        if bg.0 != target_bg {
            bg.0 = target_bg;
        }
        let target_border = BorderColor::all(inner_border);
        if *border != target_border {
            *border = target_border;
        }
    }
}

pub fn plugin(app: &mut App) {
    app.init_resource::<PresentationSyncState>()
        .init_resource::<ShaderLoadDiagnostics>()
        .add_systems(
            Update,
            (sync_presentation_on_pack_swap, sync_moddable_chrome_theme).chain(),
        );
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
    use crate::snes_chrome::spawn_snes_window;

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
    fn pack_constructed_shader_always_enables_runtime_validation() {
        let valid_wgsl = "@fragment fn fs_main(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> { return color; }";
        let shader = build_validated_pack_shader(valid_wgsl, "battle_effect.wgsl");
        assert!(matches!(shader.validate_shader, ValidateShader::Enabled));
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

        let (shaders, load_errors) = build_shader_overrides_with_diagnostics(&stack);
        assert!(load_errors.is_empty());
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

    #[test]
    fn naga_parse_and_semantic_type_errors_mark_compile_failed_and_fall_back_to_builtin() {
        // 1. WGSL syntax error.
        let broken_syntax_wgsl = "@fragment fn fs_main(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> { return color + ; }";
        let overlay_syntax = TempOverlay::new(
            "broken_wgsl_syntax",
            &[("assets/shaders/battle.effect.wgsl", broken_syntax_wgsl)],
        );
        let stack = ContentStack::mount([sandbox_dir(), overlay_syntax.0.clone()]).expect("mount");
        let (shaders, load_errors) = build_shader_overrides_with_diagnostics(&stack);
        assert!(load_errors.is_empty());
        let resolved = shaders.resolve(SHADER_SLOT_BATTLE_EFFECT).unwrap();
        assert!(resolved.used_fallback);
        assert_eq!(resolved.wgsl, pendulum_core::BUILTIN_BATTLE_EFFECT_WGSL);
        assert_eq!(shaders.diagnostics().len(), 1);

        // 2. Syntactically valid WGSL with semantic return type mismatch (`return 123;`).
        let semantic_err_wgsl = "@fragment fn fs_main(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> { return 123; }";
        let overlay_sem = TempOverlay::new(
            "broken_wgsl_semantic",
            &[("assets/shaders/battle.effect.wgsl", semantic_err_wgsl)],
        );
        let stack_sem = ContentStack::mount([sandbox_dir(), overlay_sem.0.clone()]).expect("mount");
        let (shaders_sem, load_errors_sem) = build_shader_overrides_with_diagnostics(&stack_sem);
        assert!(load_errors_sem.is_empty());
        let resolved_sem = shaders_sem.resolve(SHADER_SLOT_BATTLE_EFFECT).unwrap();
        assert!(resolved_sem.used_fallback);
        assert!(resolved_sem.owner.is_none());
        assert_eq!(resolved_sem.wgsl, pendulum_core::BUILTIN_BATTLE_EFFECT_WGSL);
        assert_eq!(shaders_sem.diagnostics().len(), 1);
        assert_eq!(
            shaders_sem.diagnostics()[0].owner.as_str(),
            "broken_wgsl_semantic"
        );

        // 3. Unavailable `@group(9) @binding(9)` uniform fails pipeline interface validation!
        let bad_binding_wgsl = r#"
            @group(9) @binding(9) var<uniform> bogus: vec4<f32>;
            @fragment
            fn fs_main(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> {
                return color + bogus;
            }
        "#;
        let overlay_bind = TempOverlay::new(
            "broken_wgsl_binding",
            &[("assets/shaders/battle.effect.wgsl", bad_binding_wgsl)],
        );
        let stack_bind =
            ContentStack::mount([sandbox_dir(), overlay_bind.0.clone()]).expect("mount");
        let (shaders_bind, load_errors_bind) = build_shader_overrides_with_diagnostics(&stack_bind);
        assert!(load_errors_bind.is_empty());
        let resolved_bind = shaders_bind.resolve(SHADER_SLOT_BATTLE_EFFECT).unwrap();
        assert!(resolved_bind.used_fallback);
        assert!(resolved_bind.owner.is_none());
        assert_eq!(shaders_bind.diagnostics().len(), 1);
        assert_eq!(
            shaders_bind.diagnostics()[0].owner.as_str(),
            "broken_wgsl_binding"
        );
    }

    #[test]
    fn non_utf8_shader_reports_real_load_error_without_nul_fabrication() {
        let overlay = TempOverlay::new("bad_utf8_shader", &[]);
        let shader_path = overlay.0.join("assets/shaders/battle.effect.wgsl");
        fs::create_dir_all(shader_path.parent().unwrap()).unwrap();
        fs::write(&shader_path, [0xFFu8, 0xFE, 0xFD]).unwrap();

        let stack = ContentStack::mount([sandbox_dir(), overlay.0.clone()]).expect("mount");
        let (shaders, load_errors) = build_shader_overrides_with_diagnostics(&stack);
        assert_eq!(load_errors.len(), 1);
        assert_eq!(load_errors[0].slot_id, SHADER_SLOT_BATTLE_EFFECT);
        assert_eq!(load_errors[0].owner.as_str(), "bad_utf8_shader");
        assert!(
            load_errors[0].message.contains("UTF-8"),
            "expected real UTF-8 error, got: {}",
            load_errors[0].message
        );
        let resolved = shaders.resolve(SHADER_SLOT_BATTLE_EFFECT).unwrap();
        assert_eq!(resolved.wgsl, pendulum_core::BUILTIN_BATTLE_EFFECT_WGSL);
    }

    #[derive(Component)]
    struct DummyWindow;

    #[test]
    fn moddable_snes_chrome_updates_live_from_theme_palette() {
        let mut app = App::new();
        let mut palette = ThemePalette::new(trusted_overlay_theme(), default_moddable_theme());
        let mut overlay = ThemeSpec::default();
        overlay.colors.insert(
            "panel.inner_bg".to_owned(),
            Rgba8::new(0x11, 0x44, 0x22, 255),
        );
        overlay.colors.insert(
            "panel.outer_border".to_owned(),
            Rgba8::new(0xee, 0xcc, 0x00, 255),
        );
        palette
            .apply_mod_overlay(&overlay, &ThemeLimits::default())
            .expect("apply overlay");
        app.insert_resource(palette);
        app.add_systems(Startup, |mut commands: Commands| {
            spawn_snes_window(
                &mut commands,
                DummyWindow,
                Node::default(),
                Node::default(),
                INNER_BG,
                10,
                |_| {},
            );
        });
        app.add_systems(Update, sync_moddable_chrome_theme);
        app.update();

        let world = app.world_mut();
        let mut outer_q = world.query_filtered::<&BorderColor, With<ModdableChromeOuter>>();
        let outer_border = outer_q.single(world).expect("outer chrome");
        assert_eq!(
            *outer_border,
            BorderColor::all(rgba8_to_color(Rgba8::new(0xee, 0xcc, 0x00, 255)))
        );

        let mut inner_q = world.query_filtered::<&BackgroundColor, With<ModdableChromeInner>>();
        let inner_bg = inner_q.single(world).expect("inner chrome");
        assert_eq!(
            inner_bg.0,
            rgba8_to_color(Rgba8::new(0x11, 0x44, 0x22, 255))
        );
    }
}
