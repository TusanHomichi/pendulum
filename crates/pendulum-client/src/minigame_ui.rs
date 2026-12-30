use bevy::prelude::*;
use pendulum_core::{ActiveTimedReflex, ReflexJudgment, ReflexPhase, WindHazardState, WindPhase};
use pendulum_schema::{FontStyle, InputBindings};

use crate::input_map::{cancel_hint_label, confirm_full_hint_label, confirm_hint_label};
use crate::launcher::LauncherState;
use crate::settings_store::SettingsState;
use crate::snes_chrome::{self, ModdableChromeInner, ModdableTextRole};
use crate::world::SimResource;

#[derive(Component)]
struct ReflexMinigamePanel;

#[derive(Component)]
struct ReflexMinigameTitleText;

#[derive(Component)]
struct ReflexMinigameBodyText;

#[derive(Component)]
struct WindHazardPanel;

#[derive(Component)]
struct WindHazardText;

#[derive(Component)]
struct WindGustTintOverlay;

pub fn plugin(app: &mut App) {
    app.add_systems(Startup, setup_minigame_and_hazard_ui)
        .add_systems(Update, (sync_reflex_minigame_panel, sync_wind_hazard_ui));
}

pub(crate) fn format_reflex_minigame_panel(
    reflex: &ActiveTimedReflex,
    item_label: Option<&str>,
    bindings: &InputBindings,
) -> (String, String) {
    let cancel_key = cancel_hint_label(bindings);
    match &reflex.phase {
        ReflexPhase::Active => {
            const SLOTS: usize = 21;
            let cursor_slot = ((usize::from(reflex.cursor_pos) * (SLOTS - 1)) + 500) / 1000;
            let good_lo = ((500usize.saturating_sub(usize::from(reflex.good_half_width)))
                * (SLOTS - 1))
                / 1000;
            let good_hi = ((500usize
                .saturating_add(usize::from(reflex.good_half_width))
                .min(1000))
                * (SLOTS - 1))
                / 1000;
            let center_slot = (SLOTS - 1) / 2;

            let mut meter = String::with_capacity(SLOTS + 2);
            meter.push('[');
            for slot in 0..SLOTS {
                if slot == cursor_slot {
                    meter.push('|');
                } else if slot == center_slot {
                    meter.push('*');
                } else if (good_lo..=good_hi).contains(&slot) {
                    meter.push('=');
                } else {
                    meter.push('-');
                }
            }
            meter.push(']');

            let last_line = match reflex.last_judgment {
                Some((ReflexJudgment::Perfect, pts)) => {
                    format!("Last Strike: PERFECT! (+{pts})")
                }
                Some((ReflexJudgment::Good, pts)) => format!("Last Strike: GOOD (+{pts})"),
                Some((ReflexJudgment::Miss, _)) => "Last Strike: MISS (+0)".to_string(),
                None => "Strike when the needle crosses '*'!".to_string(),
            };
            let secs = f32::from(reflex.round_ticks_remaining) / 60.0;
            let confirm_full = confirm_full_hint_label(bindings);
            let body = format!(
                "Round {}/{}  |  Score: {} / {}  |  Streak: {}  |  Timer: {secs:.1}s\n\nMeter:  {meter}\n{last_line}\n\n[{confirm_full}] Strike Bell    [{cancel_key}] Forfeit",
                reflex.round.saturating_add(1).min(reflex.total_rounds),
                reflex.total_rounds,
                reflex.score,
                reflex.target_score,
                reflex.streak,
            );
            (reflex.name.clone(), body)
        }
        ReflexPhase::Finished(result) => {
            let mut rewards = Vec::new();
            if result.gold_awarded > 0 {
                rewards.push(format!("+{} GP", result.gold_awarded));
            }
            if let Some((item_id, count)) = &result.item_awarded {
                let name = item_label.unwrap_or(item_id.as_str());
                rewards.push(format!("+{count}x {name}"));
            }
            let reward_line = if rewards.is_empty() {
                "No bonus prizes this attempt.".to_string()
            } else {
                format!("Prizes: {}", rewards.join(", "))
            };
            let continue_hint = format!(
                "{} / {cancel_key}",
                confirm_hint_label(bindings).replace('/', " / ")
            );
            let body = format!(
                "{}\nFinal Score: {} / {}  |  {reward_line}\n\n[{continue_hint}] Continue",
                result.summary, reflex.score, reflex.target_score
            );
            (format!("{} — Complete", reflex.name), body)
        }
    }
}

pub(crate) fn format_wind_hazard_banner(wind: WindHazardState) -> Option<String> {
    if wind.suppressed_by_flag {
        return None;
    }
    let phase_label = match wind.phase {
        WindPhase::Calm => "CALM",
        WindPhase::Warning => "GUST WARNING!",
        WindPhase::Gusting => "GALE ACTIVE!",
    };
    let shelter_label = if wind.sheltered {
        "SHELTERED"
    } else {
        "EXPOSED"
    };
    let secs = f32::from(wind.phase_ticks_remaining) / 60.0;
    Some(format!(
        "WIND: {phase_label} ({secs:.1}s)  |  {shelter_label}  |  Slips: {}",
        wind.slip_count
    ))
}

pub(crate) fn wind_overlay_alpha(wind: Option<WindHazardState>) -> f32 {
    let Some(w) = wind.filter(|w| !w.suppressed_by_flag) else {
        return 0.0;
    };
    match w.phase {
        WindPhase::Calm => 0.0,
        WindPhase::Warning => 0.07,
        WindPhase::Gusting => {
            if w.sheltered {
                0.10
            } else {
                0.18
            }
        }
    }
}

fn setup_minigame_and_hazard_ui(mut commands: Commands) {
    commands.spawn((
        WindGustTintOverlay,
        Node {
            position_type: PositionType::Absolute,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            ..default()
        },
        BackgroundColor(Color::srgba(0.68, 0.88, 1.0, 0.0)),
        Visibility::Hidden,
        GlobalZIndex(9),
    ));

    commands
        .spawn((
            WindHazardPanel,
            ModdableChromeInner::default(),
            Node {
                position_type: PositionType::Absolute,
                right: Val::Px(12.0),
                top: Val::Px(12.0),
                padding: UiRect::all(Val::Px(snes_chrome::DEFAULT_PANEL_PADDING_PX)),
                border: UiRect::all(Val::Px(snes_chrome::DEFAULT_PANEL_FRAME_PX)),
                ..default()
            },
            BackgroundColor(snes_chrome::INNER_BG),
            BorderColor::all(snes_chrome::INNER_BORDER),
            Visibility::Hidden,
            GlobalZIndex(11),
        ))
        .with_child((
            WindHazardText,
            ModdableTextRole::Body,
            Text::new(""),
            TextFont::from_font_size(14.0),
            TextColor(snes_chrome::BODY_WHITE),
        ));

    snes_chrome::spawn_snes_window(
        &mut commands,
        ReflexMinigamePanel,
        Node {
            position_type: PositionType::Absolute,
            left: Val::Percent(14.0),
            right: Val::Percent(14.0),
            top: Val::Percent(22.0),
            ..default()
        },
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(10.0),
            ..default()
        },
        snes_chrome::INNER_BG,
        22,
        |panel| {
            panel.spawn((
                ReflexMinigameTitleText,
                ModdableTextRole::Header,
                Text::new(""),
                TextFont::from_font_size(19.0),
                TextColor(snes_chrome::HEADER_GOLD),
            ));
            panel.spawn((
                ReflexMinigameBodyText,
                ModdableTextRole::Body,
                Text::new(""),
                TextFont::from_font_size(16.0),
                TextColor(snes_chrome::BODY_WHITE),
            ));
        },
    );
}

type ReflexTitleQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Text, &'static mut TextFont),
    (
        With<ReflexMinigameTitleText>,
        Without<ReflexMinigameBodyText>,
    ),
>;
type ReflexBodyQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Text, &'static mut TextFont),
    (
        With<ReflexMinigameBodyText>,
        Without<ReflexMinigameTitleText>,
    ),
>;

fn sync_reflex_minigame_panel(
    sim_res: Res<SimResource>,
    settings: Res<SettingsState>,
    launcher: Res<LauncherState>,
    mut panel_q: Query<&mut Visibility, With<ReflexMinigamePanel>>,
    mut title_q: ReflexTitleQuery,
    mut body_q: ReflexBodyQuery,
) {
    let Ok(mut vis) = panel_q.single_mut() else {
        return;
    };
    if launcher.open {
        *vis = Visibility::Hidden;
        return;
    }
    let Some(reflex) = sim_res.sim.active_timed_reflex() else {
        *vis = Visibility::Hidden;
        return;
    };
    *vis = Visibility::Visible;

    let item_label = match &reflex.phase {
        ReflexPhase::Finished(res) => res
            .item_awarded
            .as_ref()
            .and_then(|(id, _)| sim_res.sim.db().items.get(id).map(|def| def.name.as_str())),
        ReflexPhase::Active => None,
    };
    let (title, body) = format_reflex_minigame_panel(reflex, item_label, &settings.settings.input);
    let (title_px, body_px) = match settings.settings.graphics.font_style {
        FontStyle::ClassicPixel => (17.0, 14.0),
        FontStyle::ModernHd => (20.0, 16.0),
    };

    if let Ok((mut text, mut font)) = title_q.single_mut() {
        text.0 = title;
        font.font_size = FontSize::Px(title_px);
    }
    if let Ok((mut text, mut font)) = body_q.single_mut() {
        text.0 = body;
        font.font_size = FontSize::Px(body_px);
    }
}

type WindPanelQuery<'w, 's> =
    Query<'w, 's, &'static mut Visibility, (With<WindHazardPanel>, Without<WindGustTintOverlay>)>;
type WindOverlayQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut BackgroundColor, &'static mut Visibility),
    (With<WindGustTintOverlay>, Without<WindHazardPanel>),
>;

fn sync_wind_hazard_ui(
    sim_res: Res<SimResource>,
    settings: Res<SettingsState>,
    launcher: Res<LauncherState>,
    mut panel_q: WindPanelQuery,
    mut text_q: Query<(&mut Text, &mut TextFont), With<WindHazardText>>,
    mut overlay_q: WindOverlayQuery,
) {
    let hide_all = launcher.open
        || sim_res.sim.is_mode7_active()
        || sim_res.sim.active_timed_reflex().is_some();
    let wind = if hide_all {
        None
    } else {
        sim_res.sim.wind_hazard()
    };

    if let Ok(mut vis) = panel_q.single_mut() {
        if let Some(banner) = wind.and_then(format_wind_hazard_banner) {
            *vis = Visibility::Visible;
            if let Ok((mut text, mut font)) = text_q.single_mut() {
                text.0 = banner;
                font.font_size = match settings.settings.graphics.font_style {
                    FontStyle::ClassicPixel => FontSize::Px(13.0),
                    FontStyle::ModernHd => FontSize::Px(15.0),
                };
            }
        } else {
            *vis = Visibility::Hidden;
        }
    }

    let alpha = wind_overlay_alpha(wind);
    if let Ok((mut bg, mut vis)) = overlay_q.single_mut() {
        bg.0 = Color::srgba(0.68, 0.88, 1.0, alpha);
        *vis = if alpha > 0.001 {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
    }
}

#[cfg(test)]
mod tests {
    use pendulum_core::MinigameResult;

    use super::*;

    #[test]
    fn formats_reflex_panel_and_wind_hazard_banner_and_overlay_alpha() {
        let calm = WindHazardState {
            phase: WindPhase::Calm,
            phase_ticks_remaining: 90,
            sheltered: false,
            suppressed_by_flag: false,
            push_x_subpx: 0,
            push_y_subpx: 32,
            slip_count: 1,
        };
        assert_eq!(wind_overlay_alpha(Some(calm)), 0.0);
        let calm_text = format_wind_hazard_banner(calm).expect("calm banner");
        assert!(calm_text.contains("WIND: CALM (1.5s)"));
        assert!(calm_text.contains("EXPOSED"));
        assert!(calm_text.contains("Slips: 1"));

        let warning = WindHazardState {
            phase: WindPhase::Warning,
            phase_ticks_remaining: 30,
            ..calm
        };
        assert!((wind_overlay_alpha(Some(warning)) - 0.07).abs() < 1e-6);
        assert!(
            format_wind_hazard_banner(warning)
                .unwrap()
                .contains("GUST WARNING!")
        );

        let gusting_sheltered = WindHazardState {
            phase: WindPhase::Gusting,
            sheltered: true,
            ..calm
        };
        assert!((wind_overlay_alpha(Some(gusting_sheltered)) - 0.10).abs() < 1e-6);
        assert!(
            format_wind_hazard_banner(gusting_sheltered)
                .unwrap()
                .contains("SHELTERED")
        );

        let suppressed = WindHazardState {
            phase: WindPhase::Gusting,
            suppressed_by_flag: true,
            ..calm
        };
        assert!(format_wind_hazard_banner(suppressed).is_none());
        assert_eq!(wind_overlay_alpha(Some(suppressed)), 0.0);

        let pack = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mut db = pendulum_core::ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox db");
        db.minigames.insert(
            "mg.bell".to_string(),
            pendulum_schema::MinigameDef {
                name: "Pendulum Bell".to_string(),
                description: String::new(),
                music: None,
                win_flag: None,
                result_flag: None,
                reward_gold: 50,
                reward_item: Some("item.ether".to_string()),
                reward_item_count: 1,
                first_win_only_item: false,
                kind: pendulum_schema::MinigameKind::TimedReflex(
                    pendulum_schema::TimedReflexConfig::default(),
                ),
            },
        );
        let mut sim = pendulum_core::WorldSim::new(db).expect("boot sim");
        assert!(sim.start_minigame("mg.bell"));
        let active_reflex = sim.active_timed_reflex().expect("active reflex");
        let defaults = InputBindings::default();
        let (title, body) = format_reflex_minigame_panel(active_reflex, None, &defaults);
        assert_eq!(title, "Pendulum Bell");
        assert!(body.contains("Round 1/3"), "{body}");
        assert!(body.contains("Score: 0 / 200"), "{body}");
        assert!(body.contains("Meter:  ["), "{body}");

        let mut rebound = InputBindings::default();
        crate::input_map::assign_binding(
            &mut rebound,
            crate::input_map::RebindAction::Confirm,
            KeyCode::KeyJ,
        )
        .unwrap();
        crate::input_map::assign_binding(
            &mut rebound,
            crate::input_map::RebindAction::Cancel,
            KeyCode::KeyQ,
        )
        .unwrap();
        let (_, rbody) = format_reflex_minigame_panel(active_reflex, None, &rebound);
        assert!(rbody.contains("[Q] Forfeit"), "{rbody}");
        assert!(!rbody.contains("[X] Forfeit"), "{rbody}");

        let mut finished = active_reflex.clone();
        finished.phase = ReflexPhase::Finished(MinigameResult {
            won: true,
            summary: "Bell resonated! Final score 300 / 200.".to_string(),
            gold_awarded: 50,
            item_awarded: Some(("item.ether".to_string(), 1)),
        });
        finished.score = 300;
        let (ftitle, fbody) =
            format_reflex_minigame_panel(&finished, Some("Aether Phial"), &defaults);
        assert_eq!(ftitle, "Pendulum Bell — Complete");
        assert!(fbody.contains("+50 GP"), "{fbody}");
        assert!(fbody.contains("+1x Aether Phial"), "{fbody}");
        let (_, rfbody) = format_reflex_minigame_panel(&finished, Some("Aether Phial"), &rebound);
        assert!(rfbody.contains("[J / Enter / Q] Continue"), "{rfbody}");
    }
}
