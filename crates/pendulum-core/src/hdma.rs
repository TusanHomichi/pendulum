use std::f32::consts::TAU;

use pendulum_schema::{HdmaEffectConfig, HdmaPreset};

/// Standard SNES progressive vertical scanline count.
pub const SNES_SCANLINES: usize = 224;

/// Evaluated Stage-1 HDMA state for one horizontal scanline (`v in 0.0..=1.0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdmaScanlineSample {
    pub scroll_x_px: f32,
    pub tint_rgba: [f32; 4],
    pub window_alpha: f32,
}

/// Evaluates HDMA scanline scroll, vertical gradient tint, and spotlight window for `scanline_v`.
pub fn evaluate_hdma_scanline(
    cfg: &HdmaEffectConfig,
    scanline_v: f32,
    time_secs: f32,
) -> HdmaScanlineSample {
    let v = scanline_v.clamp(0.0, 1.0);
    let blend_rgb = |t: f32| -> [f32; 3] {
        let mut out = [0.0f32; 3];
        for i in 0..3 {
            let a = f32::from(cfg.top_tint[i]) / 255.0;
            let b = f32::from(cfg.bottom_tint[i]) / 255.0;
            out[i] = (a + (b - a) * t).clamp(0.0, 1.0);
        }
        out
    };
    let strength = cfg.tint_strength.clamp(0.0, 1.0);

    match cfg.preset {
        HdmaPreset::None => HdmaScanlineSample {
            scroll_x_px: 0.0,
            tint_rgba: [0.0; 4],
            window_alpha: 0.0,
        },
        HdmaPreset::WaterShimmer => {
            let phase = v * TAU * cfg.wave_frequency + time_secs * cfg.wave_speed;
            let scroll_x_px = phase.sin() * cfg.wave_amplitude_px;
            let rgb = blend_rgb(v);
            HdmaScanlineSample {
                scroll_x_px,
                tint_rgba: [rgb[0], rgb[1], rgb[2], strength],
                window_alpha: 0.0,
            }
        }
        HdmaPreset::HeatWave => {
            let p1 = v * TAU * cfg.wave_frequency - time_secs * cfg.wave_speed;
            let p2 = v * TAU * cfg.wave_frequency * 1.7 - time_secs * cfg.wave_speed * 1.3;
            let scroll_x_px = (p1.sin() * 0.75 + p2.cos() * 0.25) * cfg.wave_amplitude_px;
            let rgb = blend_rgb(v);
            HdmaScanlineSample {
                scroll_x_px,
                tint_rgba: [rgb[0], rgb[1], rgb[2], strength],
                window_alpha: 0.0,
            }
        }
        HdmaPreset::VerticalGradient => {
            let rgb = blend_rgb(v);
            HdmaScanlineSample {
                scroll_x_px: 0.0,
                tint_rgba: [rgb[0], rgb[1], rgb[2], strength],
                window_alpha: 0.0,
            }
        }
        HdmaPreset::SpotlightWindow => {
            let dist = (v - 0.5).abs();
            let edge0 = cfg.window_radius;
            let edge1 = (cfg.window_radius + cfg.window_softness).max(edge0 + 1e-4);
            let t = ((dist - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
            let window_alpha = t * t * (3.0 - 2.0 * t);
            let rgb = blend_rgb(v);
            HdmaScanlineSample {
                scroll_x_px: 0.0,
                tint_rgba: [rgb[0], rgb[1], rgb[2], strength * window_alpha],
                window_alpha,
            }
        }
    }
}

/// Samples a full 224-scanline HDMA table at `tick` (60Hz fixed rate).
pub fn sample_hdma_table(cfg: &HdmaEffectConfig, tick: u64) -> Vec<HdmaScanlineSample> {
    let time_secs = tick as f32 / 60.0;
    (0..SNES_SCANLINES)
        .map(|line| {
            let v = (line as f32 + 0.5) / SNES_SCANLINES as f32;
            evaluate_hdma_scanline(cfg, v, time_secs)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_all_hdma_scanline_presets_deterministically() {
        let mut cfg = HdmaEffectConfig {
            preset: HdmaPreset::None,
            ..HdmaEffectConfig::default()
        };
        let none_table = sample_hdma_table(&cfg, 0);
        assert_eq!(none_table.len(), SNES_SCANLINES);
        assert!(
            none_table
                .iter()
                .all(|s| s.scroll_x_px == 0.0 && s.window_alpha == 0.0 && s.tint_rgba == [0.0; 4])
        );

        cfg.preset = HdmaPreset::WaterShimmer;
        let w0 = sample_hdma_table(&cfg, 0);
        let w30 = sample_hdma_table(&cfg, 30);
        assert!(w0.iter().any(|s| s.scroll_x_px.abs() > 0.5));
        assert!(
            w0.iter()
                .all(|s| s.scroll_x_px.abs() <= cfg.wave_amplitude_px + 1e-5)
        );
        assert_ne!(w0[12].scroll_x_px, w30[12].scroll_x_px);

        cfg.preset = HdmaPreset::HeatWave;
        let h0 = sample_hdma_table(&cfg, 10);
        let h45 = sample_hdma_table(&cfg, 45);
        assert!(
            h0.iter()
                .all(|s| s.scroll_x_px.abs() <= cfg.wave_amplitude_px + 1e-5)
        );
        assert_ne!(h0[50].scroll_x_px, h45[50].scroll_x_px);

        cfg.preset = HdmaPreset::VerticalGradient;
        cfg.top_tint = [255, 0, 0, 255];
        cfg.bottom_tint = [0, 0, 255, 255];
        let g = sample_hdma_table(&cfg, 0);
        assert!(g.iter().all(|s| s.scroll_x_px == 0.0));
        assert!(g[0].tint_rgba[0] > g[223].tint_rgba[0]);
        assert!(g[223].tint_rgba[2] > g[0].tint_rgba[2]);

        cfg.preset = HdmaPreset::SpotlightWindow;
        cfg.window_radius = 0.25;
        cfg.window_softness = 0.15;
        let mid = evaluate_hdma_scanline(&cfg, 0.5, 0.0);
        let edge = evaluate_hdma_scanline(&cfg, 0.02, 0.0);
        assert_eq!(mid.window_alpha, 0.0);
        assert!((edge.window_alpha - 1.0).abs() < 1e-5);
    }
}
