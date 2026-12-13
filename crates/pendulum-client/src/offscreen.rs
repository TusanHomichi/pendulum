//! Windowless host for the ordinary client. The display and UI cameras draw
//! into the same sRGB image. A read observes that image after submission.
//! The caller owns the input clock and any files it writes.
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use bevy::asset::{AssetPath, LoadState, embedded_path};
use bevy::audio::AudioPlugin;
use bevy::gilrs::GilrsPlugin;
use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardInput, NativeKey};
use bevy::log::LogPlugin;
use bevy::prelude::*;
use bevy::render::pipelined_rendering::PipelinedRenderingPlugin;
use bevy::render::render_asset::RenderAssets;
use bevy::render::render_resource::{
    Buffer, BufferDescriptor, BufferUsages, CachedPipelineState, CommandEncoderDescriptor, MapMode,
    PipelineCache, PollType, TexelCopyBufferInfo, TexelCopyBufferLayout, TextureFormat,
};
use bevy::render::renderer::{RenderAdapterInfo, RenderDevice, RenderQueue};
use bevy::render::settings::{Backends, WgpuSettings};
use bevy::render::texture::GpuImage;
use bevy::render::{RenderApp, RenderPlugin};
use bevy::shader::ShaderCacheError;
use bevy::time::TimeUpdateStrategy;
use bevy::window::{ExitCondition, WindowPlugin};
use bevy::winit::WinitPlugin;
use pendulum_core::viewport::{SNES_LOGICAL_HEIGHT as HEIGHT, SNES_LOGICAL_WIDTH as WIDTH};
use pendulum_core::{ContentStack, WorldSim};
use pendulum_schema::{
    AspectMode, FontStyle, FramePacing, PlayerSettings, ScalingFilter, ShaderPreset,
};

use crate::crt_overlay::{DisplayOutputTarget, SceneRenderTarget};
use crate::hot_reload::DevHotReloadState;
use crate::launcher::LauncherState;
use crate::menu_state::FieldMenuState;
use crate::mod_manager::{ModManagerState, PackDirs};
use crate::settings_store::SettingsState;
use crate::world::SimResource;
use crate::{Client, ClientDisplayOptions};

// Bound failed host operations independently of the emulated clock.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The launcher's pack discovery and fallback policy are desktop concerns.
/// Mount exactly what the caller supplied, with a new directory for any
/// writes the player could make through the menus.
fn isolated_client(
    packs: &[PathBuf],
    scratch: &Path,
    display_options: ClientDisplayOptions,
) -> Result<Client, String> {
    let Some(base) = packs.first() else {
        return Err("at least one explicit pack is required".into());
    };
    fs::create_dir(scratch).map_err(|e| format!("cannot create fresh session directory: {e}"))?;
    let stack = ContentStack::mount(packs).map_err(|e| e.to_string())?;
    let db = stack.load_database().map_err(|e| e.to_string())?;
    let sim = WorldSim::new(db).map_err(|e| e.to_string())?;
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
        launcher_state,
        mod_manager_state,
        field_menu,
        hot_reload_state: DevHotReloadState::new(false),
        display_options,
    })
}

/// A single client with a manually stepped input clock. Render preparation
/// runs zero fixed steps. An input step may pause the world through the UI.
pub struct Offscreen {
    app: App,
    shaders: [Handle<Shader>; 4],
    held: BTreeSet<KeyCode>,
    buffer: Buffer,
    pitch: usize,
    ready: bool,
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
        let client = isolated_client(packs, scratch, display_options)?;
        let mut app = App::new();
        app.add_plugins(
            DefaultPlugins
                .build()
                .disable::<LogPlugin>()
                .disable::<WinitPlugin>()
                .disable::<PipelinedRenderingPlugin>()
                .disable::<AudioPlugin>()
                .disable::<GilrsPlugin>()
                .set(WindowPlugin {
                    primary_window: None,
                    exit_condition: ExitCondition::DontExit,
                    ..default()
                })
                .set(RenderPlugin {
                    render_creation: WgpuSettings {
                        backends: Some(Backends::VULKAN),
                        force_fallback_adapter: true,
                        ..default()
                    }
                    .into(),
                    synchronous_pipeline_compilation: true,
                    ..default()
                }),
        );
        app.init_resource::<DisplayOutputTarget>();
        app.insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
        client.install(&mut app);
        let assets = app.world().resource::<AssetServer>();
        let shaders = [
            embedded_path!("crt_post.wgsl"),
            embedded_path!("ppu_color_math.wgsl"),
            embedded_path!("hdma_scanline.wgsl"),
            embedded_path!("mode7_plane.wgsl"),
        ]
        .map(|path| assets.load(AssetPath::from_path_buf(path).with_source("embedded")));
        app.finish();
        app.cleanup();
        let device = app.sub_app(RenderApp).world().resource::<RenderDevice>();
        let pitch = RenderDevice::align_copy_bytes_per_row(WIDTH as usize * 4);
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("display readback"),
            size: pitch as u64 * u64::from(HEIGHT),
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut host = Self {
            app,
            shaders,
            held: BTreeSet::new(),
            buffer,
            pitch,
            ready: false,
        };
        host.prepare()?;
        Ok(host)
    }

    pub fn adapter(&self) -> &RenderAdapterInfo {
        self.app.sub_app(RenderApp).world().resource()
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
    pub fn step(&mut self, held: &[KeyCode]) {
        let desired: BTreeSet<_> = held.iter().copied().collect();
        for &key_code in self.held.symmetric_difference(&desired) {
            let state = if desired.contains(&key_code) {
                ButtonState::Pressed
            } else {
                ButtonState::Released
            };
            self.app.world_mut().write_message(KeyboardInput {
                key_code,
                logical_key: Key::Unidentified(NativeKey::Unidentified),
                state,
                text: None,
                repeat: false,
                window: Entity::PLACEHOLDER,
            });
        }
        self.held = desired;
        self.app
            .insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
        self.app.update();
        self.ready = false;
    }

    /// The render queue runs before pipeline creation. A newly ready
    /// pipeline must survive another queue pass before it can have drawn.
    fn ready_pipelines(&self) -> Result<Option<usize>, String> {
        let main = self.app.world();
        let assets = main.resource::<AssetServer>();
        for shader in &self.shaders {
            match assets.load_state(shader.id()) {
                LoadState::Loaded => {}
                LoadState::Failed(e) => return Err(format!("embedded shader failed: {e}")),
                _ => return Ok(None),
            }
        }
        let world = self.app.sub_app(RenderApp).world();
        let images = world.resource::<RenderAssets<GpuImage>>();
        let scene = &main.resource::<SceneRenderTarget>().image;
        let output = &main.resource::<DisplayOutputTarget>().0;
        if images.get(scene).is_none() || images.get(output).is_none() {
            return Ok(None);
        }
        let cache = world.resource::<PipelineCache>();
        let mut ready = 0;
        let mut waiting = cache.waiting_pipelines().next().is_some();
        for entry in cache.pipelines() {
            match &entry.state {
                CachedPipelineState::Ok(_) => ready += 1,
                CachedPipelineState::Queued
                | CachedPipelineState::Creating(_)
                | CachedPipelineState::Err(
                    ShaderCacheError::ShaderNotLoaded(_)
                    | ShaderCacheError::ShaderImportNotYetAvailable,
                ) => waiting = true,
                CachedPipelineState::Err(e) => return Err(format!("render pipeline failed: {e}")),
            }
        }
        Ok((!waiting && ready != 0).then_some(ready))
    }

    fn prepare(&mut self) -> Result<(), String> {
        if self.ready {
            return Ok(());
        }
        let start = Instant::now();
        let tick = self.sim().tick_count();
        self.app
            .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
        let mut last = None;
        while start.elapsed() < TIMEOUT {
            self.app.update();
            if self.sim().tick_count() != tick {
                return Err("render preparation advanced the simulation".into());
            }
            let ready = self.ready_pipelines()?;
            if ready.is_some() && ready == last {
                self.ready = true;
                return Ok(());
            }
            last = ready;
        }
        Err("the display and UI did not finish preparing".into())
    }

    /// Read the final display after the UI pass. Without pipelined rendering,
    /// App::update has already submitted this frame's commands on return.
    pub fn rgb24(&mut self) -> Result<Vec<u8>, String> {
        self.prepare()?;
        let world = self.app.sub_app(RenderApp).world();
        let device = world.resource::<RenderDevice>();
        let queue = world.resource::<RenderQueue>();
        let output = &self.app.world().resource::<DisplayOutputTarget>().0;
        let image = world
            .resource::<RenderAssets<GpuImage>>()
            .get(output)
            .ok_or("display texture missing")?;
        let desc = &image.texture_descriptor;
        if desc.format != TextureFormat::Rgba8UnormSrgb
            || desc.size.width != WIDTH
            || desc.size.height != HEIGHT
            || desc.size.depth_or_array_layers != 1
        {
            return Err("unexpected display texture shape or format".into());
        }
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor {
            label: Some("copy display"),
        });
        encoder.copy_texture_to_buffer(
            image.texture.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.pitch as u32),
                    rows_per_image: Some(HEIGHT),
                },
            },
            desc.size,
        );
        let submission = queue.submit([encoder.finish()]);
        let slice = self.buffer.slice(..);
        let (send, receive) = mpsc::sync_channel(1);
        slice.map_async(MapMode::Read, move |status| {
            let _ = send.send(status);
        });
        device
            .poll(PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(TIMEOUT),
            })
            .map_err(|e| format!("display readback failed: {e:?}"))?;
        receive
            .try_recv()
            .map_err(|_| "readback callback missing")?
            .map_err(|e| format!("cannot map display: {e}"))?;
        let result = slice
            .get_mapped_range()
            .map_err(|e| format!("cannot read display: {e}"))
            .and_then(|rgba| copy_rgb(&rgba, WIDTH as usize, HEIGHT as usize, self.pitch));
        self.buffer.unmap();
        result
    }
}

fn copy_rgb(rgba: &[u8], width: usize, height: usize, pitch: usize) -> Result<Vec<u8>, String> {
    if width == 0
        || height == 0
        || width > pitch / 4
        || pitch.checked_mul(height) != Some(rgba.len())
    {
        return Err("display readback has an invalid row pitch or length".into());
    }
    let mut out = Vec::with_capacity(width * height * 3);
    for row in rgba.chunks_exact(pitch) {
        for pixel in row[..width * 4].as_chunks::<4>().0 {
            out.extend_from_slice(&pixel[..3]);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_requires_an_explicit_pack_and_isolates_writes_on_each_boot() {
        let session = std::env::temp_dir().join(format!(
            "pendulum-readback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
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
}
