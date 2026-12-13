use kit_viewport::{AxisClamp, Scaling, Size, fit_scale};
use pendulum_schema::{AspectMode, ScalingFilter};

/// Classic SNES logical frame dimensions.
pub const SNES_LOGICAL_WIDTH: u32 = 256;
pub const SNES_LOGICAL_HEIGHT: u32 = 224;

/// Pixel rectangle inside the output window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewportRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Resolved presentation geometry bridging logical SNES coordinates to display pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportMetrics {
    pub logical_width: f32,
    pub logical_height: f32,
    pub pixel_aspect_x: f32,
    pub scale_factor: f32,
    pub output_rect: ViewportRect,
    pub pillarboxed_room: bool,
}

/// Computes logical viewport size and display rect for the active graphics options.
///
/// Small interior rooms narrower than the widescreen viewport are automatically
/// constrained so out-of-bounds void is never exposed.
pub fn compute_viewport(
    window_w: u32,
    window_h: u32,
    map_w_px: u32,
    map_h_px: u32,
    aspect: AspectMode,
    scaling: ScalingFilter,
) -> ViewportMetrics {
    let win_w = window_w.max(1) as f32;
    let win_h = window_h.max(1) as f32;
    let logical_h = SNES_LOGICAL_HEIGHT as f32;

    let (pixel_aspect_x, raw_logical_w) = match aspect {
        AspectMode::FourByThreeSquare => (1.0_f32, SNES_LOGICAL_WIDTH as f32),
        AspectMode::FourByThreeSnesCrt => (8.0_f32 / 7.0_f32, SNES_LOGICAL_WIDTH as f32),
        AspectMode::Widescreen => {
            let win_ratio = win_w / win_h;
            let expanded = (logical_h * win_ratio).max(SNES_LOGICAL_WIDTH as f32);
            (1.0_f32, expanded)
        }
    };

    let map_w = map_w_px.max(1) as f32;
    let map_h = map_h_px.max(1) as f32;
    let pillarboxed_room = raw_logical_w > map_w;
    let logical_w = raw_logical_w.min(map_w);
    let effective_h = logical_h.min(map_h);

    let display = Size::new(logical_w, effective_h).with_pixel_aspect_x(pixel_aspect_x);
    let scale_mode = match scaling {
        ScalingFilter::Integer => Scaling::Integer,
        ScalingFilter::SharpBilinear => Scaling::Fit { min_scale: 0.25 },
    };
    let scale_factor = fit_scale(Size::new(win_w, win_h), display, scale_mode);

    let out_w = (display.width * scale_factor).round().clamp(1.0, win_w) as u32;
    let out_h = (display.height * scale_factor).round().clamp(1.0, win_h) as u32;
    let x = window_w.saturating_sub(out_w) / 2;
    let y = window_h.saturating_sub(out_h) / 2;

    ViewportMetrics {
        logical_width: logical_w,
        logical_height: effective_h,
        pixel_aspect_x,
        scale_factor,
        output_rect: ViewportRect {
            x,
            y,
            width: out_w,
            height: out_h,
        },
        pillarboxed_room,
    }
}

/// Clamps camera center inside map bounds, centering rooms smaller than the viewport.
pub fn clamp_camera(
    target_x: f32,
    target_y: f32,
    map_w_px: f32,
    map_h_px: f32,
    view_w: f32,
    view_h: f32,
) -> (f32, f32) {
    (
        AxisClamp {
            view_span: view_w,
            map_span: map_w_px,
        }
        .clamp(target_x),
        AxisClamp {
            view_span: view_h,
            map_span: map_h_px,
        }
        .clamp(target_y),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widescreen_expands_on_large_map_and_pillarboxes_small_room() {
        let wide = compute_viewport(
            1280,
            720,
            640,
            512,
            AspectMode::Widescreen,
            ScalingFilter::SharpBilinear,
        );
        assert!(wide.logical_width > 390.0);
        assert!(!wide.pillarboxed_room);
        assert_eq!(wide.output_rect.width, 1280);
        assert_eq!(wide.output_rect.height, 720);

        let bedroom = compute_viewport(
            1280,
            720,
            256,
            224,
            AspectMode::Widescreen,
            ScalingFilter::SharpBilinear,
        );
        assert!(bedroom.pillarboxed_room);
        assert_eq!(bedroom.logical_width, 256.0);
        assert!(bedroom.output_rect.x > 0);
    }

    #[test]
    fn integer_fit_uses_both_room_extents_then_centers_the_rounded_crt_rect() {
        let view = compute_viewport(
            915,
            501,
            255,
            120,
            AspectMode::FourByThreeSnesCrt,
            ScalingFilter::Integer,
        );
        assert!(view.pillarboxed_room);
        assert_eq!((view.logical_width, view.logical_height), (255.0, 120.0));
        assert_eq!(view.scale_factor, 3.0);
        // 255 × 8/7 × 3 rounds to 874. The unmatched pixels fall on
        // the right and bottom edges.
        assert_eq!(
            view.output_rect,
            ViewportRect {
                x: 20,
                y: 70,
                width: 874,
                height: 360
            }
        );
    }

    #[test]
    fn the_client_chooses_its_minimum_scale_and_clips_to_the_window() {
        for (filter, minimum) in [
            (ScalingFilter::SharpBilinear, 0.25),
            (ScalingFilter::Integer, 1.0),
        ] {
            let view = compute_viewport(43, 41, 640, 512, AspectMode::FourByThreeSquare, filter);
            assert_eq!(view.scale_factor, minimum);
            assert_eq!(
                view.output_rect,
                ViewportRect {
                    x: 0,
                    y: 0,
                    width: 43,
                    height: 41
                }
            );
        }
    }

    #[test]
    fn snes_crt_applies_8_7_pixel_aspect_and_integer_scaling() {
        let crt = compute_viewport(
            1280,
            800,
            512,
            512,
            AspectMode::FourByThreeSnesCrt,
            ScalingFilter::Integer,
        );
        assert!((crt.pixel_aspect_x - (8.0 / 7.0)).abs() < 1e-6);
        assert_eq!(crt.scale_factor, 3.0);
        assert_eq!(crt.output_rect.height, 672);
    }

    #[test]
    fn clamp_camera_centers_small_rooms_and_clamps_large_maps() {
        assert_eq!(
            clamp_camera(20.0, 20.0, 200.0, 160.0, 256.0, 224.0),
            (100.0, 80.0)
        );
        assert_eq!(
            clamp_camera(10.0, 10.0, 640.0, 512.0, 256.0, 224.0),
            (128.0, 112.0)
        );
        assert_eq!(
            clamp_camera(630.0, 500.0, 640.0, 512.0, 256.0, 224.0),
            (512.0, 400.0)
        );
    }
}
