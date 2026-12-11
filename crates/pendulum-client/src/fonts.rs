use std::fs;
use std::path::PathBuf;

use bevy::prelude::*;
use bevy::text::{FontCx, FontSmoothing, FontSource};
use pendulum_core::ContentStack;
use pendulum_schema::FontStyle;

use crate::pixel_font_ttf::build_classic_pixel_ttf;
use crate::settings_store::SettingsState;
use crate::world::SimResource;

const PIXEL_FONT_CANDIDATES: &[&str] = &["fonts/pixel.ttf", "fonts/pixel.otf"];
const HD_FONT_CANDIDATES: &[&str] = &["fonts/hd.ttf", "fonts/hd.otf"];

/// Runtime font handles backing `FontStyle::ClassicPixel` and `FontStyle::ModernHd`.
#[derive(Resource, Debug, Clone)]
pub(crate) struct FontLibrary {
    pub(crate) builtin_pixel: Handle<Font>,
    pub(crate) pixel_override: Option<Handle<Font>>,
    pub(crate) hd_override: Option<Handle<Font>>,
    pub(crate) loaded_pack_generation: Option<u64>,
}

impl FontLibrary {
    pub(crate) fn font_source(&self, style: FontStyle) -> FontSource {
        match style {
            FontStyle::ClassicPixel => FontSource::Handle(
                self.pixel_override
                    .clone()
                    .unwrap_or_else(|| self.builtin_pixel.clone()),
            ),
            FontStyle::ModernHd => self
                .hd_override
                .clone()
                .map(FontSource::Handle)
                .unwrap_or_default(),
        }
    }

    pub(crate) const fn font_smoothing(style: FontStyle) -> FontSmoothing {
        match style {
            FontStyle::ClassicPixel => FontSmoothing::None,
            FontStyle::ModernHd => FontSmoothing::AntiAliased,
        }
    }

    pub(crate) fn reload_from_stack(
        &mut self,
        stack: &ContentStack,
        pack_generation: u64,
        fonts: &mut Assets<Font>,
    ) {
        self.pixel_override = load_pack_font_override(stack, PIXEL_FONT_CANDIDATES, fonts);
        self.hd_override = load_pack_font_override(stack, HD_FONT_CANDIDATES, fonts);
        self.loaded_pack_generation = Some(pack_generation);
    }
}

pub fn plugin(app: &mut App) {
    app.add_systems(Startup, setup_font_library)
        .add_systems(Update, (sync_pack_fonts, apply_active_font_style).chain());
}

fn setup_font_library(mut commands: Commands, mut fonts: ResMut<Assets<Font>>) {
    let builtin_pixel = fonts.add(Font::from_bytes(build_classic_pixel_ttf()));
    commands.insert_resource(FontLibrary {
        builtin_pixel,
        pixel_override: None,
        hd_override: None,
        loaded_pack_generation: None,
    });
}

fn sync_pack_fonts(
    sim_res: Option<Res<SimResource>>,
    mut fonts: ResMut<Assets<Font>>,
    mut font_lib: Option<ResMut<FontLibrary>>,
) {
    let (Some(sim_res), Some(font_lib)) = (sim_res, font_lib.as_deref_mut()) else {
        return;
    };
    if font_lib.loaded_pack_generation == Some(sim_res.pack_generation) {
        return;
    }
    font_lib.reload_from_stack(&sim_res.stack, sim_res.pack_generation, &mut fonts);
}

fn apply_active_font_style(
    settings: Option<Res<SettingsState>>,
    font_lib: Option<Res<FontLibrary>>,
    mut text_fonts: Query<&mut TextFont>,
) {
    let Some(font_lib) = font_lib else {
        return;
    };
    let style = settings
        .map(|s| s.settings.graphics.font_style)
        .unwrap_or_default();
    let target_source = font_lib.font_source(style);
    let target_smoothing = FontLibrary::font_smoothing(style);

    for mut text_font in &mut text_fonts {
        if text_font.font != target_source {
            text_font.font = target_source.clone();
        }
        if text_font.font_smoothing != target_smoothing {
            text_font.font_smoothing = target_smoothing;
        }
    }
}

fn has_sfnt_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 12
        && matches!(
            &bytes[0..4],
            [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" | b"ttcf"
        )
}

fn load_pack_font_override(
    stack: &ContentStack,
    candidates: &[&str],
    fonts: &mut Assets<Font>,
) -> Option<Handle<Font>> {
    resolve_pack_font_override(stack, candidates, fonts).map(|(_, handle)| handle)
}

fn resolve_pack_font_override(
    stack: &ContentStack,
    candidates: &[&str],
    fonts: &mut Assets<Font>,
) -> Option<(PathBuf, Handle<Font>)> {
    // The latest pack's font wins; within one pack, candidates in order.
    let mut files: Vec<(usize, usize, PathBuf)> = candidates
        .iter()
        .enumerate()
        .flat_map(|(rank, rel_path)| {
            stack
                .asset_layers(rel_path)
                .into_iter()
                .map(move |(layer, path)| (layer, rank, path))
        })
        .collect();
    files.sort_by_key(|(layer, rank, _)| (std::cmp::Reverse(*layer), *rank));
    for (_, _, path) in files {
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) => {
                warn!("failed to read pack font {}: {err}", path.display());
                continue;
            }
        };
        if !has_sfnt_magic(&bytes) {
            warn!(
                "ignoring pack font {} without a valid TTF/OTF header",
                path.display()
            );
            continue;
        }
        let font = Font::from_bytes(bytes);
        let mut probe_cx = FontCx::default();
        if probe_cx
            .collection
            .register_fonts(font.data.clone(), None)
            .is_empty()
        {
            warn!(
                "ignoring corrupt or empty pack font {}; keeping fallback",
                path.display()
            );
            continue;
        }
        return Some((path, fonts.add(font)));
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use pendulum_schema::PlayerSettings;

    use super::*;

    /// An overlay on the sandbox: fonts go under its `assets/`.
    fn overlay_manifest(id: &str) -> String {
        format!(
            r#"{{"schema_version":1,"id":"{id}","name":"{id}","version":"0.1.0","kind":"overlay","requires":{{"sandbox":"*"}}}}"#
        )
    }

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pendulum-fonts-{label}-{nanos}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn switching_font_style_updates_text_font_handles_and_smoothing() {
        let mut app = App::new();
        app.insert_resource(Assets::<Font>::default());
        app.insert_resource(SettingsState::in_memory(
            PlayerSettings::default(),
            "settings.json",
        ));
        app.add_systems(Startup, setup_font_library);
        app.add_systems(Update, (sync_pack_fonts, apply_active_font_style).chain());

        let text_entity = app
            .world_mut()
            .spawn((Text::new("Hello Clockwork"), TextFont::from_font_size(16.0)))
            .id();

        // Default FontStyle::ModernHd uses Bevy's crisp HD font + FontSmoothing::AntiAliased.
        app.update();
        let pixel_handle = app.world().resource::<FontLibrary>().builtin_pixel.clone();
        let font_default = app.world().get::<TextFont>(text_entity).expect("TextFont");
        assert_eq!(font_default.font, FontSource::default());
        assert_eq!(font_default.font_smoothing, FontSmoothing::AntiAliased);

        // Switching to ClassicPixel applies our synthesized 5x7 pixel font + FontSmoothing::None.
        app.world_mut()
            .resource_mut::<SettingsState>()
            .settings
            .graphics
            .font_style = FontStyle::ClassicPixel;
        app.update();
        let font_after_pixel = app.world().get::<TextFont>(text_entity).expect("TextFont");
        assert_eq!(
            font_after_pixel.font,
            FontSource::Handle(pixel_handle.clone())
        );
        assert_eq!(font_after_pixel.font_smoothing, FontSmoothing::None);

        // Switching back to ModernHd restores Bevy's distinct HD font + AntiAliased smoothing.
        app.world_mut()
            .resource_mut::<SettingsState>()
            .settings
            .graphics
            .font_style = FontStyle::ModernHd;
        app.update();
        let font_after_hd = app.world().get::<TextFont>(text_entity).expect("TextFont");
        assert_eq!(font_after_hd.font, FontSource::default());
        assert_ne!(font_after_hd.font, FontSource::Handle(pixel_handle));
        assert_eq!(font_after_hd.font_smoothing, FontSmoothing::AntiAliased);
    }

    #[test]
    fn loads_valid_pack_font_overrides_and_falls_back_on_corrupt_bytes() {
        let dir = temp_dir("override");
        let fonts_dir = dir.join("assets/fonts");
        fs::create_dir_all(&fonts_dir).expect("create fonts dir");

        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        fs::write(dir.join("mod.json"), overlay_manifest("font-mod")).expect("write manifest");

        // Corrupt font bytes must warn and fall back cleanly to built-in fonts.
        fs::write(fonts_dir.join("pixel.ttf"), b"not-a-font").expect("write bad pixel font");
        fs::write(fonts_dir.join("hd.otf"), b"OTTObadbytes0000").expect("write bad hd font");
        let stack = ContentStack::mount([&sandbox, &dir]).expect("mount stack");

        let mut fonts = Assets::<Font>::default();
        let builtin_pixel = fonts.add(Font::from_bytes(build_classic_pixel_ttf()));
        let mut lib = FontLibrary {
            builtin_pixel: builtin_pixel.clone(),
            pixel_override: None,
            hd_override: None,
            loaded_pack_generation: None,
        };
        lib.reload_from_stack(&stack, 1, &mut fonts);
        assert_eq!(lib.loaded_pack_generation, Some(1));
        assert!(lib.pixel_override.is_none());
        assert!(lib.hd_override.is_none());
        assert_eq!(
            lib.font_source(FontStyle::ClassicPixel),
            FontSource::Handle(builtin_pixel.clone())
        );
        assert_eq!(lib.font_source(FontStyle::ModernHd), FontSource::default());

        // Valid TrueType bytes in assets/fonts/pixel.ttf & hd.ttf replace
        // active handles once the packs are remounted (as a reload does).
        let _ = fs::remove_file(fonts_dir.join("hd.otf"));
        fs::write(fonts_dir.join("pixel.ttf"), build_classic_pixel_ttf()).expect("write pixel.ttf");
        fs::write(fonts_dir.join("hd.ttf"), build_classic_pixel_ttf()).expect("write hd.ttf");
        let stack = ContentStack::mount([&sandbox, &dir]).expect("remount stack");
        lib.reload_from_stack(&stack, 2, &mut fonts);
        assert_eq!(lib.loaded_pack_generation, Some(2));
        let px_ov = lib.pixel_override.clone().expect("pixel override");
        let hd_ov = lib.hd_override.clone().expect("hd override");
        assert_ne!(px_ov, builtin_pixel);
        assert_eq!(
            lib.font_source(FontStyle::ClassicPixel),
            FontSource::Handle(px_ov)
        );
        assert_eq!(
            lib.font_source(FontStyle::ModernHd),
            FontSource::Handle(hd_ov)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn higher_priority_pack_otf_overrides_lower_priority_pack_ttf() {
        let root = temp_dir("priority");
        let low_dir = root.join("low");
        let high_dir = root.join("high");
        fs::create_dir_all(low_dir.join("assets/fonts")).expect("create low fonts");
        fs::create_dir_all(high_dir.join("assets/fonts")).expect("create high fonts");

        fs::write(low_dir.join("mod.json"), overlay_manifest("low-font"))
            .expect("write low manifest");
        fs::write(high_dir.join("mod.json"), overlay_manifest("high-font"))
            .expect("write high manifest");

        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let valid_ttf = build_classic_pixel_ttf();
        fs::write(low_dir.join("assets/fonts/pixel.ttf"), &valid_ttf).expect("write low ttf");
        fs::write(high_dir.join("assets/fonts/pixel.otf"), &valid_ttf).expect("write high otf");

        let stack = ContentStack::mount([&sandbox, &low_dir, &high_dir]).expect("mount stack");
        let mut fonts = Assets::<Font>::default();
        let (chosen_path, _) =
            resolve_pack_font_override(&stack, PIXEL_FONT_CANDIDATES, &mut fonts)
                .expect("must resolve override");
        assert_eq!(chosen_path, high_dir.join("assets/fonts/pixel.otf"));

        // Corrupt higher-priority .otf falls back to lower-priority .ttf safely.
        fs::write(high_dir.join("assets/fonts/pixel.otf"), b"OTTOcorrupt0")
            .expect("corrupt high otf");
        let (fallback_path, _) =
            resolve_pack_font_override(&stack, PIXEL_FONT_CANDIDATES, &mut fonts)
                .expect("must fall back to lower-priority ttf");
        assert_eq!(fallback_path, low_dir.join("assets/fonts/pixel.ttf"));

        let _ = fs::remove_dir_all(&root);
    }
}
