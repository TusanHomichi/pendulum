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

    let effective_w_par = logical_w * pixel_aspect_x;
    let fit_scale = (win_w / effective_w_par).min(win_h / effective_h);
    let scale_factor = match scaling {
        ScalingFilter::Integer => fit_scale.floor().max(1.0),
        ScalingFilter::SharpBilinear => fit_scale.max(0.25),
    };

    let out_w = (effective_w_par * scale_factor).round().clamp(1.0, win_w) as u32;
    let out_h = (effective_h * scale_factor).round().clamp(1.0, win_h) as u32;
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
    let half_w = view_w * 0.5;
    let half_h = view_h * 0.5;

    let cam_x = if map_w_px <= view_w {
        map_w_px * 0.5
    } else {
        target_x.clamp(half_w, map_w_px - half_w)
    };

    let cam_y = if map_h_px <= view_h {
        map_h_px * 0.5
    } else {
        target_y.clamp(half_h, map_h_px - half_h)
    };

    (cam_x, cam_y)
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
