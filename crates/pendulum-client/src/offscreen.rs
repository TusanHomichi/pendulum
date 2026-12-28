//! Windowless host for the ordinary client. The display and UI cameras draw
//! into the same sRGB image. A read observes that image after submission.
//! The caller owns the input clock and any files it writes.
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use bevy::asset::{AssetPath, LoadState, embedded_path};
use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use kit_bevy_host::{
    AdapterReceipt, HeadlessConfig, OffscreenDriver, configure_headless_app_with, gpu_image_ready,
};
use pendulum_core::viewport::{SNES_LOGICAL_HEIGHT as HEIGHT, SNES_LOGICAL_WIDTH as WIDTH};
use pendulum_core::{ContentStack, WorldSim};
use pendulum_schema::{
    AspectMode, FontStyle, FramePacing, PlayerSettings, ScalingFilter, ShaderPreset,
};

use crate::crt_overlay::{BATTLE_EFFECT_SHADER_HANDLE, CRT_POST_SHADER_HANDLE, SceneRenderTarget};
use crate::hot_reload::DevHotReloadState;
use crate::launcher::LauncherState;
use crate::menu_state::FieldMenuState;
use crate::mod_manager::{ModManagerState, PackDirs};
use crate::overlay_render::OverlayPostState;
use crate::session_ui::SessionState;
use crate::settings_store::SettingsState;
use crate::world::SimResource;
use crate::{Client, ClientDisplayOptions};

/// Resolve a new directory outside the base pack and every overlay.
/// Both the recording and the client's isolated session use this check.
/// No path is claimed until the caller creates the returned directory.
pub fn capture_directory(packs: &[PathBuf], output: &Path) -> Result<PathBuf, String> {
    if packs.is_empty() {
        return Err("at least one explicit pack is required".into());
    }
    let inputs = packs
        .iter()
        .map(|dir| {
            kit_io::MountedDir::open(dir)
                .map_err(|e| format!("cannot open mounted pack {}: {e}", dir.display()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    kit_io::fresh_dir_path(output, &inputs)
        .map_err(|e| format!("capture output must be fresh and outside the mounted packs: {e}"))
}

/// The launcher's pack discovery and fallback policy are desktop concerns.
/// Mount exactly what the caller supplied, with a new directory for any
/// writes the player could make through the menus.
fn isolated_client(
    packs: &[PathBuf],
    scratch: &Path,
    display_options: ClientDisplayOptions,
) -> Result<Client, String> {
    PreparedCapture::new(packs, scratch)?.into_client(display_options)
}

/// A validated output name and the loaded game. Preparation opens neither
/// the GPU nor any files for writing.
pub struct PreparedCapture<'a> {
    packs: &'a [PathBuf],
    output: PathBuf,
    stack: ContentStack,
    sim: WorldSim,
}

impl<'a> PreparedCapture<'a> {
    /// Resolve the recording path and load all input before claiming it.
    pub fn new(packs: &'a [PathBuf], output: &Path) -> Result<Self, String> {
        let output = capture_directory(packs, output)?;
        let stack = ContentStack::mount(packs).map_err(|e| e.to_string())?;
        let db = stack.load_database().map_err(|e| e.to_string())?;
        let sim = stack.boot_world_sim(db).map_err(|e| e.to_string())?;
        Ok(Self {
            packs,
            output,
            stack,
            sim,
        })
    }

    /// Boot with a fresh private session inside the recording just created.
    pub fn start_session(mut self, options: ClientDisplayOptions) -> Result<Offscreen, String> {
        self.output = capture_directory(self.packs, &self.output.join("session"))?;
        Offscreen::launch(self.into_client(options)?)
    }

    fn into_client(self, display_options: ClientDisplayOptions) -> Result<Client, String> {
        let Self {
            packs,
            output: scratch,
            stack,
            sim,
        } = self;
        let base = &packs[0];
        kit_io::create_private_dir(&scratch)
            .map_err(|e| format!("cannot create fresh session directory: {e}"))?;
        let mut defaults = PlayerSettings::default();
        let graphics = &mut defaults.graphics;
        graphics.aspect_mode = AspectMode::FourByThreeSquare;
        graphics.scaling = ScalingFilter::Integer;
        graphics.frame_pacing = FramePacing::Snapped60Hz;
        graphics.shader = ShaderPreset::CrispRaw;
        graphics.font_style = FontStyle::ClassicPixel;
        let settings = SettingsState::in_memory(defaults, scratch.join("settings.json"));
        let dirs = PackDirs {
            packs_dir: scratch.join("packs"),
            base_dir: scratch.join("base"),
            sandbox_dir: base.clone(),
            extra: packs.to_vec(),
        };
        let launcher_state = LauncherState::unscanned(
            dirs.base_dir.clone(),
            dirs.sandbox_dir.clone(),
            scratch.join("roms"),
        );
        let mod_manager_state = ModManagerState::new(dirs, &settings.mods);
        let mut field_menu = FieldMenuState::new(scratch.join("saves"));
        field_menu.follow_packs(&stack);
        Ok(Client {
            stack,
            sim,
            settings,
            session_state: SessionState::playing(),
            launcher_state,
            mod_manager_state,
            field_menu,
            hot_reload_state: DevHotReloadState::new(false),
            display_options,
        })
    }
}

fn read_tick(world: &World) -> u64 {
    world.resource::<SimResource>().sim.tick_count()
}

fn readiness_gate(app: &App, shaders: &[Handle<Shader>; 5]) -> Result<bool, String> {
    let main = app.world();
    let assets = main.resource::<AssetServer>();
    for shader in shaders {
        match assets.load_state(shader.id()) {
            LoadState::Loaded => {}
            LoadState::Failed(e) => return Err(format!("embedded shader failed: {e}")),
            _ => return Ok(false),
        }
    }
    let shader_assets = main.resource::<Assets<Shader>>();
    if !shader_assets.contains(&CRT_POST_SHADER_HANDLE)
        || !shader_assets.contains(&BATTLE_EFFECT_SHADER_HANDLE)
    {
        return Ok(false);
    }
    let scene = &main.resource::<SceneRenderTarget>().image;
    if !gpu_image_ready(app, scene) {
        return Ok(false);
    }
    if let Some(overlay_state) = main.get_resource::<OverlayPostState>()
        && overlay_state
            .active_target_images()
            .any(|target| !gpu_image_ready(app, target))
    {
        return Ok(false);
    }
    Ok(true)
}

/// A single client with a manually stepped input clock. Render preparation
/// runs zero fixed steps. An input step may pause the world through the UI.
pub struct Offscreen {
    app: App,
    shaders: [Handle<Shader>; 5],
    driver: OffscreenDriver,
}

impl Offscreen {
    /// Use a fallback Vulkan adapter. Choose the ICD in the launching process.
    /// No window system, host audio or physical input devices are needed.
    pub fn new(packs: &[PathBuf], scratch: &Path) -> Result<Self, String> {
        Self::with_display_options(packs, scratch, ClientDisplayOptions::default())
    }

    /// Boot the offscreen client with explicit shared display options.
    pub fn with_display_options(
        packs: &[PathBuf],
        scratch: &Path,
        display_options: ClientDisplayOptions,
    ) -> Result<Self, String> {
        Self::launch(isolated_client(packs, scratch, display_options)?)
    }

    fn launch(client: Client) -> Result<Self, String> {
        let width = NonZeroU32::new(WIDTH).ok_or("invalid display width")?;
        let height = NonZeroU32::new(HEIGHT).ok_or("invalid display height")?;
        let config = HeadlessConfig::software_vulkan(width, height);
        let mut app = App::new();
        configure_headless_app_with(&mut app, config, |plugins| plugins.disable::<AudioPlugin>())
            .map_err(|e| e.to_string())?;
        client.install(&mut app);
        let assets = app.world().resource::<AssetServer>();
        let shaders = [
            embedded_path!("ppu_color_math.wgsl"),
            embedded_path!("ppu_overlay_world.wgsl"),
            embedded_path!("ppu_overlay_post.wgsl"),
            embedded_path!("hdma_scanline.wgsl"),
            embedded_path!("mode7_plane.wgsl"),
        ]
        .map(|path| assets.load(AssetPath::from_path_buf(path).with_source("embedded")));
        let mut driver = OffscreenDriver::finish_app(&mut app).map_err(|e| e.to_string())?;
        driver
            .prepare(&mut app, |app| readiness_gate(app, &shaders), read_tick)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            app,
            shaders,
            driver,
        })
    }

    /// Returns verified GPU adapter provenance captured on boot.
    pub fn adapter_receipt(&self) -> &AdapterReceipt {
        self.driver.adapter_receipt()
    }

    pub fn sim(&self) -> &WorldSim {
        &self.app.world().resource::<SimResource>().sim
    }

    pub fn menu_open(&self) -> bool {
        self.app.world().resource::<FieldMenuState>().open
    }

    pub fn settings_open(&self) -> bool {
        self.app.world().resource::<SettingsState>().menu_open
    }

    /// Drive the same keyboard systems and fixed step as the desktop.
    /// Direction is sampled in FixedUpdate. Discrete input is latched
    /// afterwards by Update for the next step, just as on the desktop.
    pub fn step(&mut self, held: &[KeyCode]) -> Result<(), String> {
        self.driver
            .step(&mut self.app, held)
            .map_err(|e| e.to_string())
    }

    /// Read the final display after the UI pass. Without pipelined rendering,
    /// App::update has already submitted this frame's commands on return.
    pub fn rgb24(&mut self) -> Result<Vec<u8>, String> {
        let shaders = &self.shaders;
        self.driver
            .read_rgb24(&mut self.app, |app| readiness_gate(app, shaders), read_tick)
            .map_err(|e| e.to_string())
    }

    /// Force a fresh zero-fixed-step render pass and read back the display.
    pub fn rerender_rgb24(&mut self) -> Result<Vec<u8>, String> {
        let shaders = &self.shaders;
        self.driver
            .rerender_and_read_rgb24(&mut self.app, |app| readiness_gate(app, shaders), read_tick)
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kit_bevy_host::copy_rgb;
    use std::fs;

    fn scratch_path() -> PathBuf {
        std::env::temp_dir().canonicalize().unwrap().join(format!(
            "pendulum-readback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[cfg(unix)]
    #[test]
    fn capture_session_keeps_owner_access_under_a_restrictive_umask() {
        use std::{os::unix::fs::PermissionsExt, process::Command};
        const CHILD: &str = "PENDULUM_TEST_RESTRICTIVE_MASK";
        if std::env::var_os(CHILD).is_none() {
            let name =
                "offscreen::tests::capture_session_keeps_owner_access_under_a_restrictive_umask";
            let result = Command::new("sh")
                .args(["-ec", r#"umask 0777; exec "$@""#, "mask"])
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
            return;
        }

        let session = scratch_path();
        let packs = [PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox")];
        let _client = isolated_client(&packs, &session, ClientDisplayOptions::default()).unwrap();
        let mode = fs::metadata(&session).unwrap().permissions().mode() & 0o7777;
        fs::remove_dir(&session).unwrap();
        assert_eq!(mode, 0o700, "capture directory lost owner access");
    }

    #[test]
    fn a_session_cannot_claim_a_directory_in_any_mounted_input() {
        let root = scratch_path();
        fs::create_dir(&root).unwrap();
        let packs = [root.join("base"), root.join("extra")];
        for pack in &packs {
            fs::create_dir(pack).unwrap();
            fs::write(pack.join("keep"), b"original").unwrap();
        }
        let check = |out: &Path| {
            let error = isolated_client(&packs, out, ClientDisplayOptions::default())
                .err()
                .unwrap();
            assert!(error.contains("overlap"), "{error}");
            assert!(!out.exists(), "created a directory in a mounted input");
        };
        for pack in &packs {
            check(&pack.join("session"));
            assert_eq!(fs::read(pack.join("keep")).unwrap(), b"original");
            assert_eq!(fs::read_dir(pack).unwrap().count(), 1);
        }
        #[cfg(unix)]
        {
            let alias = root.join("other-name");
            std::os::unix::fs::symlink(&packs[1], &alias).unwrap();
            check(&alias.join("session"));
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn invalid_content_cannot_claim_a_fresh_session() {
        let root = scratch_path();
        fs::create_dir(&root).unwrap();
        let packs = [root.join("empty")];
        fs::create_dir(&packs[0]).unwrap();
        let output = root.join("session");
        assert!(isolated_client(&packs, &output, ClientDisplayOptions::default()).is_err());
        assert!(!output.exists(), "invalid pack left a session behind");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn capture_requires_an_explicit_pack_and_isolates_writes_on_each_boot() {
        let session = scratch_path();
        assert!(isolated_client(&[], &session, ClientDisplayOptions::default()).is_err());
        assert!(!session.exists());
        let packs = [PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox")];
        let mut client =
            isolated_client(&packs, &session, ClientDisplayOptions::default()).unwrap();
        assert!(client.display_options.show_status_banner);
        assert_eq!(client.sim.tick_count(), 0);
        assert!(
            client
                .field_menu
                .save_store
                .dir()
                .starts_with(session.join("saves"))
        );
        let launcher = &client.launcher_state;
        assert!(launcher.candidates.is_empty() && !launcher.open);
        assert_eq!(launcher.rom_dir, session.join("roms"));
        assert!(fs::read_dir(&session).unwrap().next().is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&session).unwrap().permissions().mode() & 0o7777,
                0o700
            );
        }
        client.settings.settings.graphics.shader = ShaderPreset::CrtSubtle;
        client.settings.dirty = true;
        client.settings.save_if_dirty();
        let original = fs::read(session.join("settings.json")).unwrap();
        assert!(isolated_client(&packs, &session, ClientDisplayOptions::default()).is_err());
        assert_eq!(fs::read(session.join("settings.json")).unwrap(), original);
        fs::remove_dir_all(&session).unwrap();

        let hidden_session = session.with_extension("hidden");
        let hidden = isolated_client(
            &packs,
            &hidden_session,
            ClientDisplayOptions {
                show_status_banner: false,
            },
        )
        .unwrap();
        assert!(!hidden.display_options.show_status_banner);
        assert!(fs::read_dir(&hidden_session).unwrap().next().is_none());
        fs::remove_dir_all(&hidden_session).unwrap();
    }

    #[test]
    fn readback_requires_complete_exact_rows() {
        for (len, width, height, pitch) in [
            (7, 1, 2, 4),
            (9, 1, 2, 4),
            (8, 2, 2, 4),
            (0, 0, 1, 0),
            (0, 1, 0, 4),
            (8, 1, 2, usize::MAX),
        ] {
            assert!(copy_rgb(&vec![0; len], width, height, pitch).is_err());
        }
    }

    #[test]
    fn readback_strips_alpha_and_alignment_without_swapping_channels_or_rows() {
        let bytes = [
            1, 2, 3, 200, 4, 5, 6, 0, 9, 9, 9, 9, 7, 8, 9, 255, 10, 11, 12, 22, 9, 9, 9, 9,
        ];
        assert_eq!(
            copy_rgb(&bytes, 2, 2, 12).unwrap(),
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
        );
    }

    #[test]
    fn headless_configuration_disables_audio_and_sets_60hz_snes_target() {
        use bevy::render::RenderPlugin;
        use bevy::render::settings::WgpuSettings;
        use kit_bevy_host::DisplayOutputTarget;

        let config = HeadlessConfig::software_vulkan(
            NonZeroU32::new(WIDTH).unwrap(),
            NonZeroU32::new(HEIGHT).unwrap(),
        );
        let mut app = App::new();
        configure_headless_app_with(&mut app, config, |plugins| {
            plugins.disable::<AudioPlugin>().set(RenderPlugin {
                render_creation: WgpuSettings {
                    backends: None,
                    ..default()
                }
                .into(),
                synchronous_pipeline_compilation: true,
                ..default()
            })
        })
        .expect("configure pendulum headless app");
        assert!(!app.is_plugin_added::<AudioPlugin>());
        assert_eq!(
            app.world().resource::<DisplayOutputTarget>().size(),
            (WIDTH, HEIGHT)
        );
        assert_eq!(
            app.world().resource::<Time<Fixed>>().timestep(),
            Time::<Fixed>::from_hz(60.0).timestep()
        );
    }
}
