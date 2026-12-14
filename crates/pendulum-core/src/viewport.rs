use kit_viewport::{AxisClamp, Scaling, Size, fit_scale};
use pendulum_schema::{AspectMode, ScalingFilter};

/// Classic SNES logical frame dimensions.
pub const SNES_LOGICAL_WIDTH: u32 = 256;
pub const SNES_LOGICAL_HEIGHT: u32 = 224;
/// Maximum allowed `MapDef::bottom_blank_rows` (at least one visible scanline must remain).
pub const MAX_BOTTOM_BLANK_ROWS: u8 = (SNES_LOGICAL_HEIGHT - 1) as u8;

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

/// Resolves active bottom-blank scanlines for the current frame.
///
/// Maps opt in via `MapDef::bottom_blank_rows` (default `0`). Blanking is
/// suppressed when Mode 7 or a full-screen overlay is active so full 224-line
/// presentation is preserved there, while remaining active during indoor field
/// play and seamless on-map battles.
#[must_use]
pub const fn resolve_bottom_blank_rows(map_blank_rows: u8, suppress_blanking: bool) -> u8 {
    if suppress_blanking {
        0
    } else if map_blank_rows > MAX_BOTTOM_BLANK_ROWS {
        MAX_BOTTOM_BLANK_ROWS
    } else {
        map_blank_rows
    }
}

/// Computes how many bottom rows of a `logical_height`-tall scene target fall
/// inside the 224-line display's bottom-blank band (`y >= 224 - active_bottom_blank_rows`).
///
/// Full-height (`224`) maps return `f32::from(active_bottom_blank_rows)`.
/// Shorter centered rooms (such as `208`-line rooms padded by 8 rows top and
/// bottom inside the 224-line frame) mask only the rows overlapping the blank
/// band (`5.0` rows at `208` with `13` blank rows; `0.0` at `<= 192`).
#[must_use]
pub fn compute_local_bottom_blank_rows(logical_height: f32, active_bottom_blank_rows: u8) -> f32 {
    if active_bottom_blank_rows == 0 {
        return 0.0;
    }
    let logical_h = logical_height.max(1.0);
    let frame_h = SNES_LOGICAL_HEIGHT as f32;
    let visible_frame_rows = (frame_h - f32::from(active_bottom_blank_rows)).max(0.0);
    let top_pad = (frame_h - logical_h).max(0.0) * 0.5;
    let local_visible = (visible_frame_rows - top_pad).clamp(0.0, logical_h);
    (logical_h - local_visible).clamp(0.0, logical_h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compute_bottom_blank_cutoff_v(height: f32, rows: u8) -> f32 {
        (height - compute_local_bottom_blank_rows(height, rows)) / height
    }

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

    #[test]
    fn resolve_bottom_blank_rows_honors_opt_in_clamps_and_suppresses() {
        assert_eq!(resolve_bottom_blank_rows(0, false), 0);
        assert_eq!(resolve_bottom_blank_rows(13, false), 13);
        assert_eq!(resolve_bottom_blank_rows(13, true), 0);
        assert_eq!(resolve_bottom_blank_rows(0, true), 0);
        assert_eq!(
            resolve_bottom_blank_rows(MAX_BOTTOM_BLANK_ROWS, false),
            MAX_BOTTOM_BLANK_ROWS
        );
        assert_eq!(
            resolve_bottom_blank_rows(SNES_LOGICAL_HEIGHT as u8, false),
            MAX_BOTTOM_BLANK_ROWS
        );
        assert_eq!(
            resolve_bottom_blank_rows(u8::MAX, false),
            MAX_BOTTOM_BLANK_ROWS
        );
        assert_eq!(resolve_bottom_blank_rows(u8::MAX, true), 0);
    }

    #[test]
    fn local_bottom_blank_rows_and_cutoff_match_exact_scanline_boundaries() {
        // Default zero blanking never clips regardless of room height.
        for logical_h in [224.0, 208.0, 192.0, 160.0] {
            assert_eq!(compute_local_bottom_blank_rows(logical_h, 0), 0.0);
            assert_eq!(compute_bottom_blank_cutoff_v(logical_h, 0), 1.0);
        }

        // Standard 224-line map with 13 blank rows: 211 visible (y = 0..=210), 13 blank (211..=223).
        assert_eq!(compute_local_bottom_blank_rows(224.0, 13), 13.0);
        assert!((compute_bottom_blank_cutoff_v(224.0, 13) - (211.0 / 224.0)).abs() < 1e-6);

        // 208-line centered room (padded 8 px top/bottom): only local rows 203..=207 (display 211..=215) blank.
        assert_eq!(compute_local_bottom_blank_rows(208.0, 13), 5.0);
        assert!((compute_bottom_blank_cutoff_v(208.0, 13) - (203.0 / 208.0)).abs() < 1e-6);

        // 192-line centered room (display y = 16..=207) sits entirely above y = 211 -> 0 local rows clipped.
        assert_eq!(compute_local_bottom_blank_rows(192.0, 13), 0.0);
        assert_eq!(compute_bottom_blank_cutoff_v(192.0, 13), 1.0);

        // Verify exact pixel-center classification matching `warped_uv.y * logical_h < visible_rows`
        // across standard scales, desktop HD/4K outputs, and centered short rooms.
        let cases = [
            (224.0_f32, 224usize, 211usize, 13usize),
            (224.0, 448, 422, 26),
            (224.0, 672, 633, 39),
            (224.0, 896, 844, 52),
            (224.0, 720, 678, 42),
            (224.0, 1080, 1017, 63),
            (224.0, 1440, 1356, 84),
            (224.0, 2160, 2035, 125),
            (208.0, 208, 203, 5),
            (208.0, 624, 609, 15),
            (192.0, 192, 192, 0),
        ];
        for (logical_h, out_h, expected_visible, expected_blank) in cases {
            let local_blank = compute_local_bottom_blank_rows(logical_h, 13);
            let visible_rows = logical_h - local_blank;
            let cutoff_v = compute_bottom_blank_cutoff_v(logical_h, 13);
            let mut visible_count = 0usize;
            let mut blank_count = 0usize;
            for y in 0..out_h {
                let uv_y = (y as f32 + 0.5) / (out_h as f32);
                let visible_by_rows = local_blank <= 0.0 || uv_y * logical_h < visible_rows;
                let visible_by_uv = cutoff_v >= 1.0 || uv_y < cutoff_v;
                assert_eq!(
                    visible_by_rows, visible_by_uv,
                    "row/uv cutoff mismatch at logical_h={logical_h} out_h={out_h} y={y}"
                );
                if visible_by_rows {
                    visible_count += 1;
                } else {
                    blank_count += 1;
                }
            }
            assert_eq!(
                (visible_count, blank_count),
                (expected_visible, expected_blank),
                "unexpected visible/blank counts for logical_h={logical_h} out_h={out_h}"
            );
        }
    }
}
