use bevy::asset::{AssetPath, RenderAssetUsages, embedded_path};
use bevy::image::ImageSampler;
use bevy::mesh::MeshVertexBufferLayoutRef;
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, BlendComponent, BlendFactor, BlendOperation, BlendState, Extent3d,
    RenderPipelineDescriptor, SpecializedMeshPipelineError, TextureDimension, TextureFormat,
};
use bevy::shader::ShaderRef;
use bevy::sprite_render::{AlphaMode2d, Material2d, Material2dKey, Material2dPipeline};
use pendulum_core::{PpuOverlayPlane, PpuPlaneBuffer, PpuPlaneFormat, eval_cycled_palette};
use pendulum_schema::{BlendMode, PaletteDef};

use crate::hdma_render::PpuPlaneHdmaUniform;

pub(crate) const PALETTE_LUT_WIDTH: u32 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GpuColorMathOp {
    Blend,
    Additive,
    Subtractive,
}

impl From<BlendMode> for GpuColorMathOp {
    fn from(mode: BlendMode) -> Self {
        match mode {
            BlendMode::Additive | BlendMode::Additive5Bit => Self::Additive,
            BlendMode::Subtractive => Self::Subtractive,
            BlendMode::Normal | BlendMode::AlphaHalf => Self::Blend,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PpuColorMathKey {
    op: GpuColorMathOp,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
#[bind_group_data(PpuColorMathKey)]
pub(crate) struct PpuColorMathMaterial {
    #[texture(0)]
    #[sampler(1)]
    pub(crate) texture: Handle<Image>,
    #[uniform(2)]
    pub(crate) hdma: PpuPlaneHdmaUniform,
    #[texture(3)]
    pub(crate) palette_lut: Handle<Image>,
    pub(crate) blend: BlendMode,
}

impl From<&PpuColorMathMaterial> for PpuColorMathKey {
    fn from(material: &PpuColorMathMaterial) -> Self {
        Self {
            op: GpuColorMathOp::from(material.blend),
        }
    }
}

impl Material2d for PpuColorMathMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("ppu_color_math.wgsl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Blend
    }

    fn specialize(
        _pipeline: &Material2dPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        key: Material2dKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        let blend_mode = match key.bind_group_data.op {
            GpuColorMathOp::Blend => BlendMode::Normal,
            GpuColorMathOp::Additive => BlendMode::Additive,
            GpuColorMathOp::Subtractive => BlendMode::Subtractive,
        };
        if let Some(fragment) = &mut descriptor.fragment {
            for target in fragment.targets.iter_mut().flatten() {
                target.blend = Some(blend_state_for_mode(blend_mode));
            }
        }
        Ok(())
    }
}

pub(crate) fn blend_state_for_mode(mode: BlendMode) -> BlendState {
    match mode {
        BlendMode::Additive | BlendMode::Additive5Bit => BlendState {
            color: BlendComponent {
                src_factor: BlendFactor::SrcAlpha,
                dst_factor: BlendFactor::One,
                operation: BlendOperation::Add,
            },
            alpha: BlendComponent::OVER,
        },
        BlendMode::Subtractive => BlendState {
            color: BlendComponent {
                src_factor: BlendFactor::SrcAlpha,
                dst_factor: BlendFactor::One,
                operation: BlendOperation::ReverseSubtract,
            },
            alpha: BlendComponent::OVER,
        },
        BlendMode::Normal | BlendMode::AlphaHalf => BlendState::ALPHA_BLENDING,
    }
}

/// Packs up to 256 cycled palette colors into a `256x1` RGBA8 lookup buffer.
pub(crate) fn build_palette_lut_rgba(palette: Option<&PaletteDef>, tick: u64) -> Vec<u8> {
    let mut out = vec![0u8; (PALETTE_LUT_WIDTH * 4) as usize];
    let Some(pal) = palette else {
        return out;
    };
    let cycled = eval_cycled_palette(pal, tick);
    for (idx, c) in cycled.iter().take(PALETTE_LUT_WIDTH as usize).enumerate() {
        let off = idx * 4;
        out[off] = c.r;
        out[off + 1] = c.g;
        out[off + 2] = c.b;
        out[off + 3] = c.a;
    }
    out
}

pub(crate) fn palette_lut_to_bevy_image(rgba: Vec<u8>) -> Image {
    rgba_to_bevy_image(PALETTE_LUT_WIDTH, 1, rgba)
}

pub(crate) fn indexed_plane_to_bevy_image(width: u32, height: u32, data: Vec<u8>) -> Image {
    let mut image = Image::new(
        Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::nearest();
    image
}

pub(crate) fn plane_buffer_to_bevy_image(plane: &PpuPlaneBuffer) -> Image {
    match plane.format {
        PpuPlaneFormat::Rgba8Srgb => {
            rgba_to_bevy_image(plane.width, plane.height, plane.pixels.clone())
        }
        PpuPlaneFormat::IndexedPalette8 => {
            indexed_plane_to_bevy_image(plane.width, plane.height, plane.pixels.clone())
        }
    }
}

pub(crate) fn overlay_plane_to_bevy_image(plane: &PpuOverlayPlane) -> Image {
    match plane.format {
        PpuPlaneFormat::Rgba8Srgb => {
            rgba_to_bevy_image(plane.width, plane.height, plane.pixels.clone())
        }
        PpuPlaneFormat::IndexedPalette8 => {
            indexed_plane_to_bevy_image(plane.width, plane.height, plane.pixels.clone())
        }
    }
}

pub fn rgba_to_bevy_image(width: u32, height: u32, rgba: Vec<u8>) -> Image {
    let mut image = Image::new(
        Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        rgba,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::nearest();
    image
}

#[cfg(test)]
mod tests {
    use pendulum_schema::{PaletteCycle, Rgba8};

    use super::*;

    #[test]
    fn blend_state_for_mode_uses_gpu_add_and_reverse_subtract() {
        for mode in [BlendMode::Additive, BlendMode::Additive5Bit] {
            let add = blend_state_for_mode(mode);
            assert_eq!(add.color.operation, BlendOperation::Add);
            assert_eq!(add.color.src_factor, BlendFactor::SrcAlpha);
            assert_eq!(add.color.dst_factor, BlendFactor::One);
            assert_eq!(GpuColorMathOp::from(mode), GpuColorMathOp::Additive);
        }

        let sub = blend_state_for_mode(BlendMode::Subtractive);
        assert_eq!(sub.color.operation, BlendOperation::ReverseSubtract);
        assert_eq!(sub.color.src_factor, BlendFactor::SrcAlpha);
        assert_eq!(sub.color.dst_factor, BlendFactor::One);

        assert_eq!(
            blend_state_for_mode(BlendMode::Normal),
            BlendState::ALPHA_BLENDING
        );
    }

    #[test]
    fn build_palette_lut_rgba_rotates_cycles_and_uses_linear_indexed_texture_format() {
        let pal = PaletteDef {
            id: "lut".to_string(),
            colors: vec![
                Rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 0,
                },
                Rgba8 {
                    r: 12,
                    g: 34,
                    b: 56,
                    a: 255,
                },
                Rgba8 {
                    r: 200,
                    g: 210,
                    b: 220,
                    a: 140,
                },
            ],
            cycles: vec![PaletteCycle {
                start_index: 1,
                end_index: 2,
                interval_ticks: 10,
                reverse: false,
            }],
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };

        let lut0 = build_palette_lut_rgba(Some(&pal), 0);
        let lut10 = build_palette_lut_rgba(Some(&pal), 10);
        assert_eq!(lut0.len(), 256 * 4);
        assert_eq!(&lut0[4..8], &[12, 34, 56, 255]);
        assert_eq!(&lut0[8..12], &[200, 210, 220, 140]);
        assert_eq!(&lut10[4..8], &[200, 210, 220, 140]);
        assert_eq!(&lut10[8..12], &[12, 34, 56, 255]);

        let indexed_img = plane_buffer_to_bevy_image(&PpuPlaneBuffer {
            width: 1,
            height: 1,
            pixels: vec![1, 0, 0, 255],
            format: PpuPlaneFormat::IndexedPalette8,
            z: 0.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            high_priority: false,
            blend: BlendMode::Normal,
        });
        assert_eq!(
            indexed_img.texture_descriptor.format,
            TextureFormat::Rgba8Unorm
        );

        let srgb_lut = palette_lut_to_bevy_image(lut0);
        assert_eq!(
            srgb_lut.texture_descriptor.format,
            TextureFormat::Rgba8UnormSrgb
        );
    }

    #[test]
    fn palette_lut_preserves_imported_snes_levels_and_non_snes_rgb8() {
        let pal = PaletteDef {
            id: "snes_and_mod".to_string(),
            colors: vec![
                Rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 0,
                },
                pendulum_importer::bgr555_to_rgba8(3 | (7 << 5) | (24 << 10), 255),
                pendulum_importer::bgr555_to_rgba8(28 | (3 << 5) | (7 << 10), 255),
                // Non-SNES mod/sandbox 8-bit colors, including the old bit-replication bytes.
                Rgba8 {
                    r: 24,
                    g: 57,
                    b: 198,
                    a: 255,
                },
                Rgba8 {
                    r: 18,
                    g: 231,
                    b: 78,
                    a: 140,
                },
            ],
            cycles: Vec::new(),
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };

        let lut = build_palette_lut_rgba(Some(&pal), 0);
        assert_eq!(&lut[4..8], &[25, 58, 197, 255]);
        assert_eq!(&lut[8..12], &[230, 25, 58, 255]);
        assert_eq!(&lut[12..16], &[24, 57, 198, 255]);
        assert_eq!(&lut[16..20], &[18, 231, 78, 140]);
    }
}
