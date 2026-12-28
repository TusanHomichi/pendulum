//! Shared 16-bit SNES JRPG double-framed window chrome palette and UI builders.

use bevy::prelude::*;

/// Brushed silver-gold outer frame border matching classic 16-bit SNES RPG windows.
pub const OUTER_BORDER: Color = Color::srgb(0.92, 0.88, 0.74);
/// Recessed dark midnight gap between the outer and inner bevel frames.
pub const OUTER_BG: Color = Color::srgba(0.03, 0.05, 0.14, 0.96);
/// Inner steel-sapphire bevel border.
pub const INNER_BORDER: Color = Color::srgb(0.44, 0.60, 0.88);
/// Deep royal SNES blue interior backdrop.
pub const INNER_BG: Color = Color::srgba(0.07, 0.12, 0.30, 0.96);
/// Slightly deeper midnight-sapphire interior for bottom battle command/status windows.
pub const BATTLE_INNER_BG: Color = Color::srgba(0.06, 0.11, 0.27, 0.95);
/// Subtle divider separating left/right or top/bottom panes inside a window.
pub const PANE_DIVIDER: Color = Color::srgba(0.46, 0.62, 0.88, 0.55);

/// Warm SNES nameplate / header gold.
pub const HEADER_GOLD: Color = Color::srgb(0.98, 0.86, 0.46);
/// Crisp high-contrast body text white.
pub const BODY_WHITE: Color = Color::srgb(0.96, 0.97, 0.99);
/// Muted silver-blue footer/hint text.
pub const HINT_SILVER: Color = Color::srgb(0.76, 0.82, 0.91);

/// Party row highlight when a hero owns the active battle command menu.
pub const ACTIVE_ROW_BG: Color = Color::srgba(0.16, 0.28, 0.58, 0.92);
/// Party row subtle slate fill when waiting for ATB.
pub const IDLE_ROW_BG: Color = Color::srgba(0.05, 0.09, 0.22, 0.78);
/// Active party row accent border.
pub const ACTIVE_ROW_BORDER: Color = Color::srgb(0.98, 0.86, 0.46);
/// Idle party row subtle border.
pub const IDLE_ROW_BORDER: Color = Color::srgba(0.32, 0.46, 0.72, 0.75);

/// Recessed ATB gauge trough background.
pub const ATB_TRACK_BG: Color = Color::srgba(0.02, 0.04, 0.11, 0.95);
/// ATB gauge border.
pub const ATB_TRACK_BORDER: Color = Color::srgb(0.54, 0.68, 0.90);
/// Charging ATB fill (SNES cyan-blue).
pub const ATB_FILL_CHARGING: Color = Color::srgb(0.30, 0.74, 0.98);
/// Paused Wait-mode ATB fill (soft ice-silver).
pub const ATB_FILL_PAUSED: Color = Color::srgb(0.62, 0.74, 0.88);
/// Full / ready ATB fill pulse high (warm SNES gold).
pub const ATB_FILL_READY_HI: Color = Color::srgb(1.0, 0.90, 0.36);
/// Full / ready ATB fill pulse low (amber gold).
pub const ATB_FILL_READY_LO: Color = Color::srgb(0.92, 0.68, 0.18);

/// Healthy HP readout color.
pub const HP_OK: Color = Color::srgb(0.95, 0.97, 0.99);
/// Critical low-HP warning color (<35%).
pub const HP_LOW: Color = Color::srgb(1.0, 0.76, 0.28);
/// Defeated / KO readout color.
pub const HP_KO: Color = Color::srgb(0.94, 0.38, 0.36);
/// MP readout accent color.
pub const MP_CYAN: Color = Color::srgb(0.62, 0.88, 1.0);

/// Returns SNES-faithful HP text color based on remaining fraction (`0` = KO red, `<35%` = amber, else white).
pub fn hp_status_color(hp: u32, max_hp: u32) -> Color {
    if hp == 0 {
        HP_KO
    } else if max_hp > 0 && hp.saturating_mul(100) < max_hp.saturating_mul(35) {
        HP_LOW
    } else {
        HP_OK
    }
}

/// Returns the ATB gauge fill color reflecting charging, Wait-pause, or full-ready pulse states.
pub fn atb_bar_color(ready: bool, wait_paused: bool, tick: u64) -> Color {
    if ready {
        if (tick / 12).is_multiple_of(2) {
            ATB_FILL_READY_HI
        } else {
            ATB_FILL_READY_LO
        }
    } else if wait_paused {
        ATB_FILL_PAUSED
    } else {
        ATB_FILL_CHARGING
    }
}

/// Marker for outer SNES chrome frames styled from
/// [`kit_ui::UiTrustZone::Moddable`] theme tokens (`panel.outer_bg` /
/// `panel.outer_border`).
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct ModdableChromeOuter;

/// Marker for inner SNES chrome frames styled from
/// [`kit_ui::UiTrustZone::Moddable`] theme tokens (`panel.inner_bg` /
/// `panel.battle_inner_bg` / `panel.inner_border`).
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct ModdableChromeInner {
    pub is_battle: bool,
}

/// Spawns a hidden classic double-framed SNES window with outer marker `marker`, positioning
/// `outer_node`, and inner layout `inner_node`, invoking `build_inner` on the inner beveled panel.
pub fn spawn_snes_window<M: Component>(
    commands: &mut Commands,
    marker: M,
    outer_node: Node,
    inner_node: Node,
    inner_bg: Color,
    z_index: i32,
    build_inner: impl FnOnce(&mut ChildSpawnerCommands),
) {
    let mut outer = outer_node;
    outer.padding = UiRect::all(Val::Px(3.0));
    outer.border = UiRect::all(Val::Px(2.0));

    let mut inner = inner_node;
    inner.width = Val::Percent(100.0);
    inner.border = UiRect::all(Val::Px(2.0));

    commands
        .spawn((
            marker,
            ModdableChromeOuter,
            outer,
            BackgroundColor(OUTER_BG),
            BorderColor::all(OUTER_BORDER),
            Visibility::Hidden,
            GlobalZIndex(z_index),
        ))
        .with_children(|frame| {
            frame
                .spawn((
                    ModdableChromeInner {
                        is_battle: inner_bg == BATTLE_INNER_BG,
                    },
                    inner,
                    BackgroundColor(inner_bg),
                    BorderColor::all(INNER_BORDER),
                ))
                .with_children(build_inner);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hp_and_atb_chrome_colors_reflect_ko_low_ready_and_wait_states() {
        assert_eq!(hp_status_color(0, 100), HP_KO);
        assert_eq!(hp_status_color(30, 100), HP_LOW);
        assert_eq!(hp_status_color(35, 100), HP_OK);
        assert_eq!(hp_status_color(100, 100), HP_OK);

        assert_eq!(atb_bar_color(false, false, 0), ATB_FILL_CHARGING);
        assert_eq!(atb_bar_color(false, true, 0), ATB_FILL_PAUSED);
        assert_eq!(atb_bar_color(true, false, 0), ATB_FILL_READY_HI);
        assert_eq!(atb_bar_color(true, false, 12), ATB_FILL_READY_LO);
    }
}
