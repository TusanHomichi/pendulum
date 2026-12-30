use std::collections::BTreeMap;

use bevy::prelude::*;
use pendulum_audio::AudioRouter;
use pendulum_core::{ActiveChoice, ActiveDialogue, TileSheetData, WorldSim, decode_tile_sheet_png};
use pendulum_schema::{FontStyle, InputBindings};

use crate::ClientDisplayOptions;
use crate::fonts::TrustedOverlayText;
use crate::hot_reload::DevHotReloadState;
use crate::input_map::{
    GamepadInputState, GamepadRebindAction, RebindAction, action_primary_label, cancel_hint_label,
    confirm_hint_label, gamepad_button_glyph_label, menu_hint_label, move_hint_label,
    move_horizontal_hint_label, resolve_effective_glyphs, resolve_gamepad_button,
    settings_close_hint_label, settings_just_pressed, turbo_hint_label,
};
use crate::launcher::{LauncherInputSet, LauncherState};
use crate::menu_state::FieldMenuState;
use crate::mod_manager::ModManagerState;
use crate::ppu_render::rgba_to_bevy_image;
use crate::presentation::{TrustedOverlaySurface, resolve_trusted_overlay_style};
use crate::settings_store::{RebindTarget, SettingsState, SettingsTab};
use crate::snes_chrome::{self, ModdableAccentBorder, ModdableTextRole};
use crate::world::{SimResource, TurboState};

/// Incremental typewriter reveal tracker driven by `GameplaySettings.text_speed`.
#[derive(Resource, Debug, Default, Clone)]
pub struct DialogueRevealState {
    active_signature: String,
    full_text: String,
    total_chars: usize,
    revealed_chars: usize,
}

impl DialogueRevealState {
    pub fn clear(&mut self) {
        self.active_signature.clear();
        self.full_text.clear();
        self.total_chars = 0;
        self.revealed_chars = 0;
    }

    pub fn sync_with_dialogue(&mut self, dialogue: Option<&ActiveDialogue>, text_speed: u8) {
        let Some(dlg) = dialogue else {
            self.clear();
            return;
        };
        let joined = dlg.lines.join("\n");
        let sig = format!("{}\0{joined}", dlg.dialogue_id);
        if sig != self.active_signature {
            self.active_signature = sig;
            self.total_chars = joined.chars().count();
            self.full_text = joined;
            self.revealed_chars = if text_speed == 0 {
                self.total_chars
            } else {
                usize::from(text_speed).min(self.total_chars)
            };
        } else if text_speed == 0 {
            self.revealed_chars = self.total_chars;
        }
    }

    pub fn advance_tick(&mut self, dialogue: Option<&ActiveDialogue>, text_speed: u8) {
        let prev_sig = self.active_signature.clone();
        self.sync_with_dialogue(dialogue, text_speed);
        if dialogue.is_some()
            && text_speed > 0
            && self.active_signature == prev_sig
            && self.revealed_chars < self.total_chars
        {
            self.revealed_chars =
                (self.revealed_chars + usize::from(text_speed)).min(self.total_chars);
        }
    }

    pub fn is_complete(&self) -> bool {
        self.revealed_chars >= self.total_chars
    }

    pub fn complete_now(&mut self) {
        self.revealed_chars = self.total_chars;
    }

    pub fn visible_text(&self) -> String {
        if self.revealed_chars >= self.total_chars {
            self.full_text.clone()
        } else {
            self.full_text.chars().take(self.revealed_chars).collect()
        }
    }
}

/// Input ordering set separating Settings overlay input from Launcher/World input.
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SettingsInputSet;

#[derive(Component)]
struct StatusBanner;

#[derive(Component)]
struct DialoguePanel;

#[derive(Component)]
struct DialogueSpeakerRow;

/// Cached 48×48 character portrait textures loaded from the active pack stack.
#[derive(Resource, Debug, Default)]
pub(crate) struct DialoguePortraitCache {
    pack_generation: Option<u64>,
    by_character_id: BTreeMap<String, Handle<Image>>,
}

impl DialoguePortraitCache {
    pub(crate) fn get(&self, char_id: &str) -> Option<Handle<Image>> {
        self.by_character_id.get(char_id).cloned()
    }
}

#[derive(Component)]
struct DialoguePortraitBadge;

#[derive(Component)]
struct DialoguePortraitImage;

#[derive(Component)]
struct DialoguePortraitGlyph;

#[derive(Component)]
struct DialogueSpeakerText;

#[derive(Component)]
struct DialogueBodyText;

#[derive(Component)]
struct SettingsOverlay;

#[derive(Component)]
struct SettingsListText;

#[derive(Component)]
struct SettingsFooterText;

pub fn plugin(app: &mut App) {
    app.init_resource::<DialogueRevealState>()
        .init_resource::<DialoguePortraitCache>()
        .init_resource::<ClientDisplayOptions>()
        .add_systems(Startup, setup_ui)
        .add_systems(
            Update,
            (
                handle_settings_input
                    .in_set(SettingsInputSet)
                    .before(LauncherInputSet),
                sync_dialogue_portraits,
                sync_status_banner,
                sync_dialogue_panel,
                sync_settings_overlay,
            )
                .chain(),
        );
}

fn setup_ui(
    mut commands: Commands,
    display: Res<ClientDisplayOptions>,
    palette: Option<Res<kit_bevy_shell::presentation::ThemePalette>>,
) {
    if display.show_status_banner {
        commands
            .spawn((
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(12.0),
                    top: Val::Px(12.0),
                    padding: UiRect::axes(Val::Px(10.0), Val::Px(6.0)),
                    ..default()
                },
                BackgroundColor(Color::srgba(0.05, 0.06, 0.10, 0.78)),
                GlobalZIndex(10),
            ))
            .with_child((
                StatusBanner,
                Text::new("Pendulum"),
                TextFont::from_font_size(14.0),
                TextColor(Color::srgb(0.92, 0.90, 0.84)),
            ));
    }

    // Bottom classic SNES double-framed JRPG dialogue window with speaker nameplate & portrait badge.
    snes_chrome::spawn_snes_window(
        &mut commands,
        DialoguePanel,
        Node {
            position_type: PositionType::Absolute,
            left: Val::Percent(10.0),
            right: Val::Percent(10.0),
            bottom: Val::Px(24.0),
            ..default()
        },
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(8.0),
            ..default()
        },
        snes_chrome::INNER_BG,
        20,
        |box_node| {
            box_node
                .spawn((
                    DialogueSpeakerRow,
                    Node {
                        flex_direction: FlexDirection::Row,
                        align_items: AlignItems::Center,
                        column_gap: Val::Px(10.0),
                        ..default()
                    },
                    Visibility::Inherited,
                ))
                .with_children(|header| {
                    header
                        .spawn((
                            DialoguePortraitBadge,
                            ModdableAccentBorder,
                            Node {
                                width: Val::Px(28.0),
                                height: Val::Px(28.0),
                                justify_content: JustifyContent::Center,
                                align_items: AlignItems::Center,
                                border: UiRect::all(Val::Px(2.0)),
                                ..default()
                            },
                            BackgroundColor(Color::srgb(0.22, 0.36, 0.62)),
                            BorderColor::all(snes_chrome::HEADER_GOLD),
                        ))
                        .with_children(|badge| {
                            badge.spawn((
                                DialoguePortraitImage,
                                ImageNode::default(),
                                Node {
                                    width: Val::Px(48.0),
                                    height: Val::Px(48.0),
                                    display: Display::None,
                                    ..default()
                                },
                            ));
                            badge.spawn((
                                DialoguePortraitGlyph,
                                ModdableTextRole::Body,
                                Text::new(""),
                                TextFont::from_font_size(14.0),
                                TextColor(snes_chrome::BODY_WHITE),
                            ));
                        });
                    header.spawn((
                        DialogueSpeakerText,
                        ModdableTextRole::Header,
                        Text::new(""),
                        TextFont::from_font_size(18.0),
                        TextColor(snes_chrome::HEADER_GOLD),
                    ));
                });
            box_node.spawn((
                DialogueBodyText,
                ModdableTextRole::Body,
                Text::new(""),
                TextFont::from_font_size(17.0),
                TextColor(snes_chrome::BODY_WHITE),
            ));
        },
    );

    // Centered live Settings & QoL overlay (protected TrustedOverlay surface).
    let trusted = resolve_trusted_overlay_style(palette.as_deref());
    commands
        .spawn((
            SettingsOverlay,
            TrustedOverlaySurface,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Percent(18.0),
                right: Val::Percent(18.0),
                top: Val::Percent(5.0),
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(8.0),
                padding: UiRect::all(Val::Px(trusted.padding_px)),
                border: UiRect::all(Val::Px(trusted.frame_px)),
                ..default()
            },
            BackgroundColor(trusted.panel_bg),
            BorderColor::all(trusted.border),
            Visibility::Hidden,
            GlobalZIndex(30),
        ))
        .with_children(|panel| {
            panel.spawn((
                TrustedOverlayText,
                Text::new("PENDULUM — GRAPHICS, AUDIO & GAMEPLAY OPTIONS"),
                TextFont::from_font_size(18.0),
                TextColor(trusted.header),
            ));
            panel.spawn((
                SettingsListText,
                TrustedOverlayText,
                Text::new(""),
                TextFont::from_font_size(14.0),
                TextColor(trusted.text),
            ));
            panel.spawn((
                SettingsFooterText,
                TrustedOverlayText,
                Text::new(""),
                TextFont::from_font_size(12.0),
                TextColor(Color::srgb(0.72, 0.76, 0.84)),
            ));
        });
}

pub(crate) fn handle_settings_input(
    keys: Res<ButtonInput<KeyCode>>,
    gamepad: Option<Res<GamepadInputState>>,
    launcher: Res<LauncherState>,
    mod_manager: Option<Res<ModManagerState>>,
    mut menu: ResMut<FieldMenuState>,
    mut settings: ResMut<SettingsState>,
) {
    if menu.consume_escape_lock()
        || launcher.open
        || mod_manager.as_ref().is_some_and(|m| m.blocks_other_input())
    {
        return;
    }
    let gp = gamepad.as_deref();

    if settings.menu_open
        && let Some(target) = settings.awaiting_rebind
    {
        match target {
            RebindTarget::Keyboard(_) => {
                if keys.just_pressed(KeyCode::F1) || gp.is_some_and(|g| g.cancel || g.settings) {
                    settings.awaiting_rebind = None;
                    settings.status_note = Some("Rebind cancelled.".to_string());
                    menu.mark_world_input_locked();
                    return;
                }
                if let Some(pressed) = keys.get_just_pressed().copied().next() {
                    settings.apply_rebind_key(pressed);
                    settings.save_if_dirty();
                }
            }
            RebindTarget::Gamepad(_) => {
                if keys.just_pressed(KeyCode::F1) || keys.just_pressed(KeyCode::Escape) {
                    settings.awaiting_rebind = None;
                    settings.status_note = Some("Gamepad rebind cancelled.".to_string());
                    menu.mark_world_input_locked();
                    return;
                }
                if let Some(button) = gp.and_then(|g| g.just_pressed_buttons.first().copied()) {
                    let glyphs = resolve_effective_glyphs(
                        settings.settings.input.glyphs,
                        gp.and_then(|g| g.detected_glyphs),
                    );
                    settings.apply_rebind_gamepad(button, glyphs);
                    settings.save_if_dirty();
                }
            }
        }
        menu.mark_world_input_locked();
        return;
    }

    if settings_just_pressed(&keys, &settings.settings.input)
        || gp.is_some_and(|g| g.settings)
        || (settings.menu_open && gp.is_some_and(|g| g.cancel))
    {
        settings.menu_open = !settings.menu_open;
        if !settings.menu_open {
            settings.awaiting_rebind = None;
            settings.save_if_dirty();
        }
        menu.mark_world_input_locked();
        return;
    }

    if !settings.menu_open {
        return;
    }
    menu.mark_world_input_locked();

    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let effective_glyphs = resolve_effective_glyphs(
        settings.settings.input.glyphs,
        gp.and_then(|g| g.detected_glyphs),
    );
    let gp_reset = gp.is_some_and(|g| g.rescan);

    if (shift && keys.just_pressed(KeyCode::Tab))
        || keys.just_pressed(KeyCode::BracketLeft)
        || gp.is_some_and(|g| g.tab_prev)
    {
        settings.switch_tab(-1);
    } else if keys.just_pressed(KeyCode::Tab)
        || keys.just_pressed(KeyCode::BracketRight)
        || gp.is_some_and(|g| g.tab_next)
    {
        settings.switch_tab(1);
    } else if keys.just_pressed(KeyCode::ArrowUp)
        || keys.just_pressed(KeyCode::KeyW)
        || gp.is_some_and(|g| g.nav_up)
    {
        settings.move_selection(-1);
    } else if keys.just_pressed(KeyCode::ArrowDown)
        || keys.just_pressed(KeyCode::KeyS)
        || gp.is_some_and(|g| g.nav_down)
    {
        settings.move_selection(1);
    } else if keys.just_pressed(KeyCode::KeyR) || gp_reset {
        settings.reset_keybinds();
        settings.save_if_dirty();
    } else if settings.selected_rebind_target().is_some()
        && (keys.just_pressed(KeyCode::Enter)
            || keys.just_pressed(KeyCode::Space)
            || gp.is_some_and(|g| g.confirm))
    {
        settings.begin_rebind();
    } else if settings.active_tab == SettingsTab::Gamepad
        && (keys.just_pressed(KeyCode::ArrowLeft)
            || keys.just_pressed(KeyCode::KeyA)
            || gp.is_some_and(|g| g.nav_left))
    {
        settings.cycle_selected_gamepad_binding(-1, effective_glyphs);
        settings.save_if_dirty();
    } else if settings.active_tab == SettingsTab::Gamepad
        && (keys.just_pressed(KeyCode::ArrowRight)
            || keys.just_pressed(KeyCode::KeyD)
            || gp.is_some_and(|g| g.nav_right))
    {
        settings.cycle_selected_gamepad_binding(1, effective_glyphs);
        settings.save_if_dirty();
    } else if keys.just_pressed(KeyCode::ArrowLeft)
        || keys.just_pressed(KeyCode::KeyA)
        || gp.is_some_and(|g| g.nav_left)
    {
        settings.adjust_selected(-1);
        settings.save_if_dirty();
    } else if keys.just_pressed(KeyCode::ArrowRight)
        || keys.just_pressed(KeyCode::KeyD)
        || keys.just_pressed(KeyCode::Enter)
        || keys.just_pressed(KeyCode::Space)
        || gp.is_some_and(|g| g.nav_right || g.confirm)
    {
        settings.adjust_selected(1);
        settings.save_if_dirty();
    }
}

fn sync_status_banner(
    sim_res: Res<SimResource>,
    settings: Res<SettingsState>,
    hot_reload: Option<Res<DevHotReloadState>>,
    turbo: Option<Res<TurboState>>,
    mut banner_q: Query<(&mut Text, &mut TextFont), With<StatusBanner>>,
) {
    let Ok((mut text, mut font)) = banner_q.single_mut() else {
        return;
    };
    let turbo_mult = turbo
        .as_ref()
        .is_some_and(|t| t.active)
        .then_some(settings.settings.gameplay.turbo_multiplier.clamp(2, 4));
    text.0 = format_status_banner(
        &sim_res.sim,
        hot_reload.as_ref().is_some_and(|h| h.is_enabled()),
        turbo_mult,
        &settings.settings.input,
    );
    font.font_size = match settings.settings.graphics.font_style {
        FontStyle::ClassicPixel => FontSize::Px(13.0),
        FontStyle::ModernHd => FontSize::Px(15.0),
    };
}

fn format_status_banner(
    sim: &WorldSim,
    dev_mode: bool,
    turbo_multiplier: Option<u8>,
    bindings: &InputBindings,
) -> String {
    let map = sim.current_map();
    let map_name = &map.name;
    let packs = sim.db().pack_ids.join(" -> ");
    let keys_held = sim.item_count("item.brass_key");
    let gold = sim.gold();
    let confirm_key = action_primary_label(bindings, RebindAction::Confirm);
    let confirm_hint = confirm_hint_label(bindings);
    let cancel_key = cancel_hint_label(bindings);
    let menu_hint = menu_hint_label(bindings);
    let settings_key = action_primary_label(bindings, RebindAction::Settings);
    let move_hint = move_hint_label(bindings);
    let horiz_hint = move_horizontal_hint_label(bindings);
    let turbo_key = turbo_hint_label(bindings);
    let era_segment = sim
        .current_era_def()
        .map(|era| {
            if era.year_label.is_empty() {
                format!("{}  |  ", era.name)
            } else {
                format!("{} ({})  |  ", era.name, era.year_label)
            }
        })
        .unwrap_or_default();
    let action_hint = if sim.active_mode7_race().is_some() {
        format!("[{horiz_hint}] Steer  [{confirm_hint}] Turbo Boost  [{cancel_key}] Forfeit")
    } else if sim.active_timed_reflex().is_some() {
        format!("[{confirm_hint}] Strike on Center  [{cancel_key}] Forfeit")
    } else if sim.is_mode7_flight_active() {
        format!(
            "[{move_hint}] Steer/Fly  [{confirm_key}/{cancel_key}] Land  [{settings_key}] Options  [F2] Launcher  [F3] Mods"
        )
    } else if sim.can_board_overworld_vehicle() {
        let craft = map
            .mode7
            .as_ref()
            .and_then(|cfg| cfg.vehicle_name.as_deref())
            .unwrap_or("Craft");
        format!(
            "[{move_hint}] Move  [{confirm_key}] Board {craft}  [{menu_hint}] Menu  [{settings_key}] Options  [F2] Launcher  [F3] Mods  [{turbo_key}] Turbo"
        )
    } else if sim.wind_hazard().is_some_and(|w| !w.suppressed_by_flag) {
        format!(
            "[{move_hint}] Brace in Shelter During Gusts  [{confirm_key}] Act  [{menu_hint}] Menu"
        )
    } else {
        format!(
            "[{move_hint}] Move  [{confirm_hint}] Act  [{menu_hint}] Menu  [{settings_key}] Options  [F2] Launcher  [F3] Mods  [{turbo_key}] Turbo"
        )
    };
    let ng_segment = if sim.clear_count() > 0 {
        format!("  |  [NG+ x{}]", sim.clear_count())
    } else {
        String::new()
    };
    let turbo_segment = turbo_multiplier
        .map(|mult| format!("  |  [TURBO {mult}x]"))
        .unwrap_or_default();
    let dev_segment = if dev_mode {
        "  |  [DEV: F5 Reload]"
    } else {
        ""
    };
    format!(
        "{era_segment}{map_name}{ng_segment}  |  Packs: {packs}  |  GP: {gold}  |  Keys: {keys_held}  |  {action_hint}{turbo_segment}{dev_segment}"
    )
}

fn format_dialogue_text(dialogue: &ActiveDialogue, confirm_label: &str) -> (String, String) {
    (
        dialogue.speaker.clone().unwrap_or_default(),
        format!(
            "{}\n\n[Confirm / {confirm_label} to continue]",
            dialogue.lines.join("\n")
        ),
    )
}

fn format_choice_text(choice: &ActiveChoice, confirm_label: &str) -> (String, String) {
    let mut lines = choice.lines.clone();
    if !lines.is_empty() {
        lines.push(String::new());
    }
    for (idx, option) in choice.options.iter().enumerate() {
        let marker = if idx == choice.selected { ">" } else { " " };
        lines.push(format!("{marker} {option}"));
    }
    lines.push(String::new());
    lines.push(format!(
        "[Up/Down] Choose   [Confirm / {confirm_label}] Select"
    ));
    (choice.speaker.clone().unwrap_or_default(), lines.join("\n"))
}

/// Computes a deterministic speaker portrait monogram and accent color for the dialogue nameplate.
pub(crate) fn speaker_badge_style(speaker: &str, sim: &WorldSim) -> (String, Color) {
    let trimmed = speaker.trim();
    if trimmed.is_empty() {
        return (String::new(), Color::srgb(0.22, 0.36, 0.62));
    }
    let monogram: String = trimmed
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect::<String>()
        .to_ascii_uppercase();
    let label = if monogram.is_empty() {
        "?".to_string()
    } else {
        monogram
    };

    // Party/roster characters get distinct heroic nameplate accents; NPCs hash to a warm palette.
    if let Some((idx, _)) = sim
        .party()
        .iter()
        .enumerate()
        .find(|(_, id)| sim.character_name(id).eq_ignore_ascii_case(trimmed))
    {
        let palette = [
            Color::srgb(0.20, 0.42, 0.78),
            Color::srgb(0.68, 0.26, 0.34),
            Color::srgb(0.24, 0.56, 0.42),
        ];
        return (label, palette[idx % palette.len()]);
    }

    let hash = trimmed.bytes().fold(0u32, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(u32::from(b))
    });
    let npc_palette = [
        Color::srgb(0.46, 0.34, 0.18),
        Color::srgb(0.32, 0.40, 0.54),
        Color::srgb(0.42, 0.28, 0.48),
        Color::srgb(0.26, 0.46, 0.38),
    ];
    (label, npc_palette[(hash as usize) % npc_palette.len()])
}

type DialogueSpeakerQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Text, &'static mut TextFont),
    (
        With<DialogueSpeakerText>,
        Without<DialogueBodyText>,
        Without<DialoguePortraitGlyph>,
    ),
>;
type DialogueBodyQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Text, &'static mut TextFont),
    (
        With<DialogueBodyText>,
        Without<DialogueSpeakerText>,
        Without<DialoguePortraitGlyph>,
    ),
>;
fn sync_dialogue_portraits(
    sim_res: Option<Res<SimResource>>,
    mut cache: ResMut<DialoguePortraitCache>,
    images: Option<ResMut<Assets<Image>>>,
) {
    let (Some(sim_res), Some(mut images)) = (sim_res, images) else {
        return;
    };
    if cache.pack_generation == Some(sim_res.pack_generation) {
        return;
    }
    cache.by_character_id.clear();
    cache.pack_generation = Some(sim_res.pack_generation);
    for (char_id, def) in &sim_res.sim.db().characters {
        let Some(rel_path) = def.portrait.as_deref() else {
            continue;
        };
        let Some(abs_path) = sim_res.stack.resolve_file(rel_path) else {
            continue;
        };
        let Ok(sheet) = decode_tile_sheet_png(abs_path.as_path(), 4) else {
            continue;
        };
        let rgba: Vec<u8> = match &sheet.data {
            TileSheetData::Indexed {
                indices,
                fallback_palette,
                ..
            } => indices
                .iter()
                .flat_map(|&idx| {
                    let c = fallback_palette.get(usize::from(idx)).copied().unwrap_or(
                        pendulum_schema::Rgba8 {
                            r: 0,
                            g: 0,
                            b: 0,
                            a: 255,
                        },
                    );
                    [c.r, c.g, c.b, 255]
                })
                .collect(),
            TileSheetData::Rgba(pixels) => {
                pixels.iter().flat_map(|c| [c.r, c.g, c.b, c.a]).collect()
            }
        };
        let handle = images.add(rgba_to_bevy_image(sheet.width, sheet.height, rgba));
        cache.by_character_id.insert(char_id.clone(), handle);
    }
}

fn resolve_speaker_portrait(
    speaker: &str,
    sim: &WorldSim,
    cache: &DialoguePortraitCache,
) -> Option<Handle<Image>> {
    let trimmed = speaker.trim();
    if trimmed.is_empty() {
        return None;
    }
    for (char_id, def) in &sim.db().characters {
        if (char_id.eq_ignore_ascii_case(trimmed)
            || def.name.eq_ignore_ascii_case(trimmed)
            || sim.character_name(char_id).eq_ignore_ascii_case(trimmed))
            && let Some(handle) = cache.by_character_id.get(char_id)
        {
            return Some(handle.clone());
        }
    }
    None
}

type DialoguePortraitGlyphQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Text, &'static mut Node),
    (
        With<DialoguePortraitGlyph>,
        Without<DialogueSpeakerText>,
        Without<DialogueBodyText>,
        Without<DialoguePortraitBadge>,
        Without<DialoguePortraitImage>,
    ),
>;
type DialoguePortraitBadgeQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut BackgroundColor, &'static mut Node),
    (
        With<DialoguePortraitBadge>,
        Without<DialoguePortraitImage>,
        Without<DialoguePortraitGlyph>,
    ),
>;
type DialoguePortraitImageQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut ImageNode, &'static mut Node),
    (
        With<DialoguePortraitImage>,
        Without<DialoguePortraitBadge>,
        Without<DialoguePortraitGlyph>,
    ),
>;

#[allow(clippy::too_many_arguments)]
fn sync_dialogue_panel(
    sim_res: Res<SimResource>,
    settings: Res<SettingsState>,
    gamepad: Option<Res<GamepadInputState>>,
    portrait_cache: Option<Res<DialoguePortraitCache>>,
    mut dialogue_reveal: Option<ResMut<DialogueRevealState>>,
    mut panel_q: Query<&mut Visibility, (With<DialoguePanel>, Without<DialogueSpeakerRow>)>,
    mut speaker_row_q: Query<&mut Visibility, (With<DialogueSpeakerRow>, Without<DialoguePanel>)>,
    mut badge_q: DialoguePortraitBadgeQuery,
    mut portrait_img_q: DialoguePortraitImageQuery,
    mut glyph_q: DialoguePortraitGlyphQuery,
    mut speaker_q: DialogueSpeakerQuery,
    mut body_q: DialogueBodyQuery,
) {
    let Ok(mut vis) = panel_q.single_mut() else {
        return;
    };
    let confirm_label = resolve_effective_glyphs(
        settings.settings.input.glyphs,
        gamepad.as_ref().and_then(|g| g.detected_glyphs),
    )
    .label();
    let (speaker, body) = if let Some(choice) = sim_res.sim.active_choice() {
        if let Some(reveal) = dialogue_reveal.as_deref_mut() {
            reveal.clear();
        }
        format_choice_text(choice, confirm_label)
    } else if let Some(dialogue) = sim_res.sim.active_dialogue() {
        if let Some(reveal) = dialogue_reveal.as_deref_mut() {
            reveal.sync_with_dialogue(Some(dialogue), settings.settings.gameplay.text_speed);
            let shown = reveal.visible_text();
            let prompt_action = if reveal.is_complete() {
                "to continue"
            } else {
                "to finish"
            };
            (
                dialogue.speaker.clone().unwrap_or_default(),
                format!("{shown}\n\n[Confirm / {confirm_label} {prompt_action}]"),
            )
        } else {
            format_dialogue_text(dialogue, confirm_label)
        }
    } else {
        if let Some(reveal) = dialogue_reveal.as_deref_mut() {
            reveal.clear();
        }
        *vis = Visibility::Hidden;
        return;
    };
    *vis = Visibility::Visible;

    let (speaker_size, body_size) = match settings.settings.graphics.font_style {
        FontStyle::ClassicPixel => (16.0, 15.0),
        FontStyle::ModernHd => (19.0, 18.0),
    };

    let has_speaker = !speaker.trim().is_empty();
    let portrait_handle = portrait_cache
        .as_deref()
        .and_then(|cache| resolve_speaker_portrait(&speaker, &sim_res.sim, cache));
    let (badge_glyph, badge_color) = speaker_badge_style(&speaker, &sim_res.sim);
    if let Ok(mut row_vis) = speaker_row_q.single_mut() {
        *row_vis = if has_speaker {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
    }
    let show_portrait = portrait_handle.is_some();
    if let Ok((mut bg, mut node)) = badge_q.single_mut() {
        bg.0 = badge_color;
        let dim = if show_portrait { 52.0 } else { 28.0 };
        node.width = Val::Px(dim);
        node.height = Val::Px(dim);
    }
    if let Ok((mut img, mut node)) = portrait_img_q.single_mut() {
        if let Some(handle) = portrait_handle {
            img.image = handle;
            node.display = Display::Flex;
        } else {
            node.display = Display::None;
        }
    }
    if let Ok((mut glyph, mut node)) = glyph_q.single_mut() {
        glyph.0 = badge_glyph;
        node.display = if show_portrait {
            Display::None
        } else {
            Display::Flex
        };
    }

    if let Ok((mut text, mut font)) = speaker_q.single_mut() {
        text.0 = speaker;
        font.font_size = FontSize::Px(speaker_size);
    }
    if let Ok((mut text, mut font)) = body_q.single_mut() {
        text.0 = body;
        font.font_size = FontSize::Px(body_size);
    }
}

fn sync_settings_overlay(
    settings: Res<SettingsState>,
    gamepad: Option<Res<GamepadInputState>>,
    sim_res: Res<SimResource>,
    mut overlay_q: Query<&mut Visibility, With<SettingsOverlay>>,
    mut list_q: Query<&mut Text, (With<SettingsListText>, Without<SettingsFooterText>)>,
    mut footer_q: Query<&mut Text, (With<SettingsFooterText>, Without<SettingsListText>)>,
) {
    let Ok(mut vis) = overlay_q.single_mut() else {
        return;
    };
    if !settings.menu_open {
        *vis = Visibility::Hidden;
        return;
    }
    *vis = Visibility::Visible;

    let effective_glyphs = resolve_effective_glyphs(
        settings.settings.input.glyphs,
        gamepad.as_deref().and_then(|g| g.detected_glyphs),
    );

    if let Ok(mut list) = list_q.single_mut() {
        let tabs: Vec<String> = SettingsTab::ALL
            .iter()
            .map(|&tab| {
                if tab == settings.active_tab {
                    format!("[ {} ]", tab.label())
                } else {
                    format!("  {}  ", tab.label())
                }
            })
            .collect();
        let mut lines = vec![tabs.join("   "), String::new()];
        for (idx, (label, value)) in settings
            .rows_for_glyphs(effective_glyphs)
            .into_iter()
            .enumerate()
        {
            let marker = if idx == settings.selected_row {
                ">"
            } else {
                " "
            };
            lines.push(format!("{marker} {label:<18}  < {value} >"));
        }
        list.0 = lines.join("\n");
    }

    if let Ok(mut footer) = footer_q.single_mut() {
        let gains = AudioRouter::gains(&settings.settings.audio);
        let packs = sim_res.sim.db().pack_ids.join(" -> ");
        let resolved_track = sim_res
            .sim
            .active_music()
            .and_then(|id| AudioRouter::resolve_music(&sim_res.stack, id, &settings.settings.audio))
            .map_or_else(|| "none (silent)".to_string(), |track| format!("{track:?}"));
        let mut notes = Vec::new();
        if let Some(notice) = settings.persistence_notice() {
            notes.push(notice);
        }
        if let Some(note) = settings.status_note.as_deref() {
            notes.push(note.to_string());
        }
        let note_line = if notes.is_empty() {
            String::new()
        } else {
            format!("{}\n", notes.join("\n"))
        };
        let settings_close = settings_close_hint_label(&settings.settings.input);
        let gp_binds = &settings.settings.input.gamepad;
        let gp_confirm = gamepad_button_glyph_label(
            resolve_gamepad_button(gp_binds, GamepadRebindAction::Confirm, effective_glyphs),
            effective_glyphs,
        );
        let gp_tab_prev = gamepad_button_glyph_label(
            resolve_gamepad_button(gp_binds, GamepadRebindAction::TabPrev, effective_glyphs),
            effective_glyphs,
        );
        let gp_tab_next = gamepad_button_glyph_label(
            resolve_gamepad_button(gp_binds, GamepadRebindAction::TabNext, effective_glyphs),
            effective_glyphs,
        );
        let tab_hint = match settings.active_tab {
            SettingsTab::General => {
                "[Left/Right/Enter] Edit (auto-saved)   [R] Reset Inputs".to_string()
            }
            SettingsTab::Keyboard => "[Enter/Space] Capture Key   [R] Reset Keyboard".to_string(),
            SettingsTab::Gamepad => {
                format!(
                    "[Enter/{gp_confirm}] Capture Button   [Left/Right] Cycle   [R] Reset Gamepad"
                )
            }
        };
        footer.0 = format!(
            "{note_line}Active Pack Stack: {packs}\nMusic Track: {resolved_track}\nEffective Audio Gains: music={:.0}%  sfx={:.0}%  ambient={:.0}%\n[Tab / [ / ] / {gp_tab_prev}-{gp_tab_next}] Tabs   [Up/Down] Select   {tab_hint}   [{settings_close}] Close",
            gains.music * 100.0,
            gains.sfx * 100.0,
            gains.ambient * 100.0
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pendulum_core::ContentStack;

    use super::*;

    #[test]
    fn formats_choice_dialogue_and_era_status_banner() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let db = ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");
        let sim = WorldSim::new(db).expect("boot sandbox sim");

        let defaults = InputBindings::default();
        let banner = format_status_banner(&sim, false, None, &defaults);
        assert!(banner.contains("Clockwork Present (1000 C.E.)"), "{banner}");
        assert!(banner.contains("Clockwork Square"), "{banner}");
        assert!(banner.contains("[F3] Mods"), "{banner}");
        assert!(banner.contains("[F4] Turbo"), "{banner}");
        assert!(!banner.contains("[DEV: F5 Reload]"), "{banner}");
        assert!(!banner.contains("[TURBO"), "{banner}");

        let dev_turbo_banner = format_status_banner(&sim, true, Some(3), &defaults);
        assert!(
            dev_turbo_banner.contains("[DEV: F5 Reload]"),
            "{dev_turbo_banner}"
        );
        assert!(
            dev_turbo_banner.contains("[TURBO 3x]"),
            "{dev_turbo_banner}"
        );

        let dialogue = ActiveDialogue {
            dialogue_id: "dlg.test".to_string(),
            speaker: Some("Guide".to_string()),
            lines: vec!["Line one".to_string(), "Line two".to_string()],
        };
        let (spk, body) = format_dialogue_text(&dialogue, "Nintendo");
        assert_eq!(spk, "Guide");
        assert!(body.contains("Line one\nLine two"));
        assert!(body.contains("Nintendo"));

        let (glyph, _color) = speaker_badge_style("Guide", &sim);
        assert_eq!(glyph, "GU");
        let (empty_glyph, _) = speaker_badge_style("   ", &sim);
        assert!(empty_glyph.is_empty());

        let mut reveal = DialogueRevealState::default();
        reveal.sync_with_dialogue(Some(&dialogue), 2);
        assert_eq!(reveal.visible_text(), "Li");
        assert!(!reveal.is_complete());
        reveal.advance_tick(Some(&dialogue), 2);
        assert_eq!(reveal.visible_text(), "Line");
        reveal.complete_now();
        assert!(reveal.is_complete());
        assert_eq!(reveal.visible_text(), "Line one\nLine two");
        reveal.sync_with_dialogue(Some(&dialogue), 0);
        assert!(reveal.is_complete());

        let choice = ActiveChoice {
            dialogue_id: "choice.test".to_string(),
            speaker: Some("Chronokeeper".to_string()),
            lines: vec!["Choose a path:".to_string()],
            options: vec!["Rest at inn".to_string(), "Depart".to_string()],
            selected: 1,
        };
        let (cspk, cbody) = format_choice_text(&choice, "Xbox");
        assert_eq!(cspk, "Chronokeeper");
        assert!(cbody.contains("  Rest at inn\n> Depart"), "{cbody}");
        assert!(cbody.contains("[Up/Down] Choose"), "{cbody}");
        assert!(cbody.contains("Xbox"), "{cbody}");
    }

    #[test]
    fn status_banner_reflects_rebound_cancel_and_confirm_keys_in_race_reflex_and_flight() {
        use pendulum_core::{FLIGHT_TRANSITION_TICKS, InputFrame};
        use pendulum_schema::{
            MapDef, MapKind, MapSpawn, MinigameDef, MinigameKind, Mode7Config, Mode7RaceConfig,
            SpawnAnchor, TimedReflexConfig,
        };

        use crate::input_map::assign_binding;

        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mut db = ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");
        let track = MapDef {
            id: "speedway".to_string(),
            name: "Speedway".to_string(),
            width: 16,
            height: 32,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Overworld,
            era: None,
            mode7: Some(Mode7Config {
                cruise_altitude_px: 26.0,
                wrap_edges: true,
                ..Mode7Config::default()
            }),
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 16 * 32],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 8,
                tile_y: 28,
                facing: "up".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        };
        db.maps.insert("speedway".to_string(), track);
        db.minigames.insert(
            "mg.race".to_string(),
            MinigameDef {
                name: "Brass Sprint".to_string(),
                description: String::new(),
                music: None,
                win_flag: None,
                result_flag: None,
                reward_gold: 50,
                reward_item: None,
                reward_item_count: 1,
                first_win_only_item: false,
                kind: MinigameKind::Mode7Race(Mode7RaceConfig {
                    track_map: "speedway".to_string(),
                    racer_name: "Brass Skimmer".to_string(),
                    rival_name: "Iron Comet".to_string(),
                    start_tile_x: 8,
                    start_tile_y: 28,
                    road_half_width_px: 48,
                    course_length_px: 480,
                    base_speed_subpx: 48,
                    boost_speed_subpx: 80,
                    steer_speed_subpx: 32,
                    boost_charges: 3,
                    boost_duration_ticks: 45,
                    rival_speed_subpx: 50,
                    rival_surge_subpx: 4,
                    countdown_ticks: 10,
                    time_limit_ticks: 600,
                }),
            },
        );
        db.minigames.insert(
            "mg.bell".to_string(),
            MinigameDef {
                name: "Pendulum Bell".to_string(),
                description: String::new(),
                music: None,
                win_flag: None,
                result_flag: None,
                reward_gold: 50,
                reward_item: None,
                reward_item_count: 1,
                first_win_only_item: false,
                kind: MinigameKind::TimedReflex(TimedReflexConfig::default()),
            },
        );

        let mut rebound = InputBindings::default();
        assign_binding(&mut rebound, RebindAction::Confirm, KeyCode::KeyJ).unwrap();
        assign_binding(&mut rebound, RebindAction::Cancel, KeyCode::KeyQ).unwrap();

        let mut enter_cancel = InputBindings::default();
        assign_binding(&mut enter_cancel, RebindAction::Cancel, KeyCode::Enter).unwrap();

        let mut sim = WorldSim::new(db.clone()).expect("boot sandbox sim");
        assert!(sim.start_minigame("mg.race"));
        let race_banner = format_status_banner(&sim, false, None, &rebound);
        assert!(
            race_banner.contains("[J/Enter] Turbo Boost  [Q] Forfeit"),
            "{race_banner}"
        );
        assert!(!race_banner.contains("[X] Forfeit"), "{race_banner}");

        let race_claimed = format_status_banner(&sim, false, None, &enter_cancel);
        assert!(
            race_claimed.contains("[Z] Turbo Boost  [Enter] Forfeit"),
            "{race_claimed}"
        );

        let mut sim = WorldSim::new(db.clone()).expect("boot reflex sim");
        assert!(sim.start_minigame("mg.bell"));
        let reflex_banner = format_status_banner(&sim, false, None, &rebound);
        assert!(
            reflex_banner.contains("[J/Enter] Strike on Center  [Q] Forfeit"),
            "{reflex_banner}"
        );
        assert!(!reflex_banner.contains("[X] Forfeit"), "{reflex_banner}");

        let mut sim = WorldSim::new(db).expect("boot flight sim");
        sim.enter_map("clockwork_overworld", Some("from_square"))
            .expect("enter overworld");
        for _ in 0..22 {
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        for _ in 0..usize::from(FLIGHT_TRANSITION_TICKS) {
            sim.tick(InputFrame::default());
        }
        let flight_banner = format_status_banner(&sim, false, None, &rebound);
        assert!(flight_banner.contains("[J/Q] Land"), "{flight_banner}");
        assert!(!flight_banner.contains("/X] Land"), "{flight_banner}");
    }

    #[test]
    fn hiding_status_banner_keeps_default_visible_and_leaves_in_game_ui_active() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        use pendulum_core::InputFrame;
        use pendulum_schema::PlayerSettings;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("pendulum-ui-banner-{}-{nanos}", std::process::id()));
        fs::create_dir(&root).unwrap();

        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let build_app = |display: Option<ClientDisplayOptions>| {
            let stack = ContentStack::mount([&pack]).expect("mount sandbox");
            let db = stack.load_database().expect("load sandbox");
            let sim = WorldSim::new(db).expect("boot sandbox sim");
            let mut app = App::new();
            app.insert_resource(ButtonInput::<KeyCode>::default())
                .insert_resource(LauncherState::unscanned(
                    root.join("base"),
                    pack.clone(),
                    root.join("roms"),
                ))
                .insert_resource(SettingsState::in_memory(
                    PlayerSettings::default(),
                    root.join("settings.json"),
                ))
                .insert_resource(FieldMenuState::new(root.join("saves")))
                .insert_resource(SimResource {
                    sim,
                    stack,
                    pack_generation: 0,
                    rendered_map_id: "clockwork_square".to_string(),
                    queued_confirm: false,
                    queued_cancel: false,
                });
            if let Some(opts) = display {
                app.insert_resource(opts);
            }
            app.add_plugins(super::plugin);
            app
        };

        // Default preserves the visible status banner and populates its text.
        let mut default_app = build_app(None);
        default_app.update();
        let default_world = default_app.world_mut();
        let mut text_q = default_world.query_filtered::<&Text, With<StatusBanner>>();
        assert!(
            text_q
                .single(default_world)
                .unwrap()
                .0
                .contains("Clockwork Square")
        );

        // Skip only the desktop banner. Both in-game panels still respond to state.
        let mut hidden_app = build_app(Some(ClientDisplayOptions {
            show_status_banner: false,
        }));
        hidden_app.update();
        {
            let world = hidden_app.world_mut();
            let mut banners = world.query_filtered::<Entity, With<StatusBanner>>();
            assert!(banners.iter(world).next().is_none());
            let mut dlg_q = world.query_filtered::<&Visibility, With<DialoguePanel>>();
            assert_eq!(*dlg_q.single(world).unwrap(), Visibility::Hidden);
            let mut settings_q = world.query_filtered::<&Visibility, With<SettingsOverlay>>();
            assert_eq!(*settings_q.single(world).unwrap(), Visibility::Hidden);
        }

        // Opening Settings and triggering in-game dialogue still activates those overlays.
        hidden_app
            .world_mut()
            .resource_mut::<SettingsState>()
            .menu_open = true;
        {
            let sim = &mut hidden_app.world_mut().resource_mut::<SimResource>().sim;
            for _ in 0..20 {
                sim.tick(InputFrame {
                    move_y: -1,
                    ..InputFrame::default()
                });
            }
            sim.tick(InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            });
            assert!(sim.active_dialogue().is_some());
        }
        hidden_app.update();
        {
            let world = hidden_app.world_mut();
            let mut banners = world.query_filtered::<Entity, With<StatusBanner>>();
            assert!(banners.iter(world).next().is_none());
            let mut dlg_q = world.query_filtered::<&Visibility, With<DialoguePanel>>();
            assert_eq!(*dlg_q.single(world).unwrap(), Visibility::Visible);
            let mut settings_q = world.query_filtered::<&Visibility, With<SettingsOverlay>>();
            assert_eq!(*settings_q.single(world).unwrap(), Visibility::Visible);
        }
        assert!(!root.join("settings.json").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn settings_overlay_tabs_capture_keyboard_and_gamepad_rebinds() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pendulum-settings-tabs-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create temp dir");

        let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox");
        let sim = WorldSim::new(db).expect("boot sandbox sim");

        let mut app = App::new();
        app.insert_resource(ButtonInput::<KeyCode>::default())
            .insert_resource(GamepadInputState::default())
            .insert_resource(LauncherState::unscanned(
                root.join("base"),
                pack,
                root.join("roms"),
            ))
            .insert_resource(SettingsState::open(
                root.join("settings.json"),
                &kit_settings::MigrationContext::default(),
            ))
            .insert_resource(FieldMenuState::new(root.join("saves")))
            .insert_resource(SimResource {
                sim,
                stack,
                pack_generation: 0,
                rendered_map_id: String::new(),
                queued_confirm: false,
                queued_cancel: false,
            })
            .add_plugins(plugin);

        let press_key = |app: &mut App, key: KeyCode| {
            app.insert_resource(GamepadInputState::default());
            let mut keys = ButtonInput::<KeyCode>::default();
            keys.press(key);
            app.insert_resource(keys);
            app.update();
        };

        // Open Settings -> General tab, switch to Keyboard tab via Tab.
        press_key(&mut app, KeyCode::F1);
        assert!(app.world().resource::<SettingsState>().menu_open);
        assert_eq!(
            app.world().resource::<SettingsState>().active_tab,
            SettingsTab::General
        );

        press_key(&mut app, KeyCode::Tab);
        assert_eq!(
            app.world().resource::<SettingsState>().active_tab,
            SettingsTab::Keyboard
        );

        // Select Turbo (row 8), start capture with Enter, bind to KeyT.
        app.world_mut().resource_mut::<SettingsState>().selected_row = 8;
        press_key(&mut app, KeyCode::Enter);
        assert_eq!(
            app.world().resource::<SettingsState>().awaiting_rebind,
            Some(RebindTarget::Keyboard(RebindAction::Turbo))
        );
        press_key(&mut app, KeyCode::KeyT);
        assert_eq!(
            app.world().resource::<SettingsState>().settings.input.turbo,
            "KeyT"
        );
        assert!(
            app.world()
                .resource::<SettingsState>()
                .awaiting_rebind
                .is_none()
        );

        // Switch to Gamepad tab via BracketRight, capture Turbo = LeftTrigger2 via GamepadInputState.
        press_key(&mut app, KeyCode::BracketRight);
        assert_eq!(
            app.world().resource::<SettingsState>().active_tab,
            SettingsTab::Gamepad
        );
        app.world_mut().resource_mut::<SettingsState>().selected_row = 4; // Turbo
        press_key(&mut app, KeyCode::Enter);
        assert_eq!(
            app.world().resource::<SettingsState>().awaiting_rebind,
            Some(RebindTarget::Gamepad(
                crate::input_map::GamepadRebindAction::Turbo
            ))
        );

        // Deliver a fresh gamepad button press on the next Update frame.
        app.insert_resource(ButtonInput::<KeyCode>::default());
        let mut gp = GamepadInputState::default();
        gp.connected = true;
        gp.detected_glyphs = Some(pendulum_schema::ControllerGlyphs::Xbox);
        gp.just_pressed_buttons.push(GamepadButton::LeftTrigger2);
        app.insert_resource(gp);
        app.update();

        assert_eq!(
            app.world()
                .resource::<SettingsState>()
                .settings
                .input
                .gamepad
                .turbo,
            "LeftTrigger2"
        );

        // Tab header renders in SettingsListText and footer reflects rebound gamepad prompts.
        let list_text = app
            .world_mut()
            .query_filtered::<&Text, With<SettingsListText>>()
            .single(app.world())
            .expect("settings list text")
            .0
            .clone();
        assert!(list_text.contains("[ Gamepad ]"), "{list_text}");
        assert!(list_text.contains("LT"), "{list_text}");

        // Swap Confirm -> East (B on Xbox) and TabPrev -> LeftThumb (L3), verify footer updates.
        {
            let mut st = app.world_mut().resource_mut::<SettingsState>();
            crate::input_map::assign_gamepad_binding(
                &mut st.settings.input.gamepad,
                GamepadRebindAction::Confirm,
                GamepadButton::East,
                pendulum_schema::ControllerGlyphs::Xbox,
            )
            .unwrap();
            crate::input_map::assign_gamepad_binding(
                &mut st.settings.input.gamepad,
                GamepadRebindAction::TabPrev,
                GamepadButton::LeftThumb,
                pendulum_schema::ControllerGlyphs::Xbox,
            )
            .unwrap();
        }
        app.insert_resource(ButtonInput::<KeyCode>::default());
        let mut gp_idle = GamepadInputState::default();
        gp_idle.connected = true;
        gp_idle.detected_glyphs = Some(pendulum_schema::ControllerGlyphs::Xbox);
        app.insert_resource(gp_idle);
        app.update();

        let footer_text = app
            .world_mut()
            .query_filtered::<&Text, With<SettingsFooterText>>()
            .single(app.world())
            .expect("settings footer text")
            .0
            .clone();
        assert!(
            footer_text.contains("[Enter/B] Capture Button"),
            "footer must reflect swapped Confirm=B: {footer_text}"
        );
        assert!(
            footer_text.contains("L3-RB] Tabs"),
            "footer must reflect rebound TabPrev=L3: {footer_text}"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
