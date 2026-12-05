use bevy::prelude::*;
use pendulum_schema::ShaderPreset;

use crate::settings_store::SettingsState;

/// Stage 2 display presentation overlay for live CRT scanline presets.
///
/// Milestone 2 upgrades this stage to a full offscreen `wgpu`/WGSL post-process
/// pass once indexed-palette SNES tileset textures are active; keeping the same
/// `ShaderPreset` contract lets players test presets live in Milestone 0.
#[derive(Component)]
struct ScanlineOverlay;

#[derive(Component)]
struct ScanlineStripe;

pub fn plugin(app: &mut App) {
    app.add_systems(Startup, spawn_scanline_overlay)
        .add_systems(Update, sync_shader_preset);
}

fn spawn_scanline_overlay(mut commands: Commands) {
    commands
        .spawn((
            ScanlineOverlay,
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                flex_direction: FlexDirection::Column,
                justify_content: JustifyContent::SpaceBetween,
                ..default()
            },
            Visibility::Hidden,
            GlobalZIndex(5),
        ))
        .with_children(|root| {
            for idx in 0..180 {
                let alpha = if idx % 2 == 0 { 0.16 } else { 0.0 };
                root.spawn((
                    ScanlineStripe,
                    Node {
                        width: Val::Percent(100.0),
                        height: Val::Px(2.0),
                        ..default()
                    },
                    BackgroundColor(Color::srgba(0.0, 0.0, 0.0, alpha)),
                ));
            }
        });
}

fn sync_shader_preset(
    settings: Res<SettingsState>,
    mut overlay_q: Query<&mut Visibility, With<ScanlineOverlay>>,
    mut stripes_q: Query<&mut BackgroundColor, With<ScanlineStripe>>,
) {
    if !settings.is_changed() {
        return;
    }

    let Ok(mut vis) = overlay_q.single_mut() else {
        return;
    };

    let alpha = match settings.settings.graphics.shader {
        ShaderPreset::CrispRaw => {
            *vis = Visibility::Hidden;
            return;
        }
        ShaderPreset::CrtSubtle => 0.12,
        ShaderPreset::CrtClassic => 0.26,
    };

    *vis = Visibility::Visible;
    for (idx, mut bg) in stripes_q.iter_mut().enumerate() {
        bg.0 = Color::srgba(0.0, 0.0, 0.0, if idx % 2 == 0 { alpha } else { 0.0 });
    }
}
