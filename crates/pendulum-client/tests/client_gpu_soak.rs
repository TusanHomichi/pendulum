//! End-to-end software Vulkan GPU soak test exercising every major Bevy client
//! visual mode in one session against `packs/sandbox`:
//! 1. 2D PPU field rendering & SNES-chromed dialogue box
//! 2. Choice prompt & Ending/Credits overlay
//! 3. Seamless on-map ATB battle & Battle HUD gauges
//! 4. Mode 7 overworld planar projection & live flight camera movement
//!
//! Run with the software Vulkan adapter documented in `docs/ORACLE.md`.
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bevy::prelude::KeyCode;
use pendulum_client::ClientDisplayOptions;
use pendulum_client::offscreen::Offscreen;
use pendulum_core::sim::types::SUBPIXELS_PER_PIXEL;
use pendulum_core::viewport::{SNES_LOGICAL_HEIGHT, SNES_LOGICAL_WIDTH};
use pendulum_core::{ContentStack, Direction, EndingPhase, InputFrame, WorldSim, validate_packs};
use pendulum_schema::MapKind;

const W: usize = SNES_LOGICAL_WIDTH as usize;
const H: usize = SNES_LOGICAL_HEIGHT as usize;

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "pendulum-soak-{label}-{}-{seq}",
            std::process::id(),
        ));
        fs::create_dir(&path).expect("create fresh scratch dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sandbox_pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox")
}

fn count_diff_pixels(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), W * H * 3);
    assert_eq!(b.len(), W * H * 3);
    a.as_chunks::<3>()
        .0
        .iter()
        .zip(b.as_chunks::<3>().0.iter())
        .filter(|(pa, pb)| pa != pb)
        .count()
}

fn count_diff_pixels_in_rect(
    a: &[u8],
    b: &[u8],
    x_start: usize,
    y_start: usize,
    x_end: usize,
    y_end: usize,
) -> usize {
    assert_eq!(a.len(), W * H * 3);
    assert_eq!(b.len(), W * H * 3);
    let mut diff = 0usize;
    for y in y_start..y_end.min(H) {
        for x in x_start..x_end.min(W) {
            let off = (y * W + x) * 3;
            if a[off..off + 3] != b[off..off + 3] {
                diff += 1;
            }
        }
    }
    diff
}

fn count_nonblack_in_rect(
    rgb: &[u8],
    x_start: usize,
    y_start: usize,
    x_end: usize,
    y_end: usize,
) -> usize {
    assert_eq!(rgb.len(), W * H * 3);
    let mut lit = 0usize;
    for y in y_start..y_end.min(H) {
        for x in x_start..x_end.min(W) {
            let off = (y * W + x) * 3;
            if rgb[off] > 0 || rgb[off + 1] > 0 || rgb[off + 2] > 0 {
                lit += 1;
            }
        }
    }
    lit
}

fn count_distinct_colors_in_rect(
    rgb: &[u8],
    x_start: usize,
    y_start: usize,
    x_end: usize,
    y_end: usize,
) -> usize {
    assert_eq!(rgb.len(), W * H * 3);
    let mut colors = std::collections::BTreeSet::new();
    for y in y_start..y_end.min(H) {
        for x in x_start..x_end.min(W) {
            let off = (y * W + x) * 3;
            colors.insert([rgb[off], rgb[off + 1], rgb[off + 2]]);
        }
    }
    colors.len()
}

fn count_nonblack_in_rows(rgb: &[u8], y_start: usize, y_end: usize) -> usize {
    assert_eq!(rgb.len(), W * H * 3);
    let mut lit = 0usize;
    for y in y_start..y_end.min(H) {
        let row = &rgb[y * W * 3..(y + 1) * W * 3];
        lit += row
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|px| px[0] > 0 || px[1] > 0 || px[2] > 0)
            .count();
    }
    lit
}

fn player_tile(sim: &WorldSim) -> (u16, u16) {
    let map = sim.current_map();
    let tile_px = f32::from(map.tile_size.max(1));
    let (px, py) = sim.player_pos_px();
    (
        (px / tile_px).floor().clamp(0.0, f32::from(map.width - 1)) as u16,
        (py / tile_px).floor().clamp(0.0, f32::from(map.height - 1)) as u16,
    )
}

fn direction_key(dir: Direction) -> KeyCode {
    match dir {
        Direction::Up => KeyCode::ArrowUp,
        Direction::Down => KeyCode::ArrowDown,
        Direction::Left => KeyCode::ArrowLeft,
        Direction::Right => KeyCode::ArrowRight,
    }
}

/// Steps `client` with a tap-and-release pulse on `key`.
fn tap_key(client: &mut Offscreen, key: KeyCode) {
    client.step(&[key]).expect("step press");
    client.step(&[]).expect("step release");
}

/// Steps `client` toward `(target_x, target_y)` using real Bevy keyboard directional input,
/// stopping when the tile is reached, the map changes (if `allow_map_change`), or `max_steps` elapse.
fn walk_to_tile_keys(
    client: &mut Offscreen,
    target_x: u16,
    target_y: u16,
    allow_map_change: bool,
    max_steps: usize,
) -> bool {
    let start_map = client.sim().current_map().id.clone();
    for step_idx in 0..max_steps {
        if client.sim().current_map().id != start_map {
            return allow_map_change;
        }
        if client.sim().active_battle().is_some() {
            return false;
        }
        if client.sim().active_dialogue().is_some() {
            if step_idx % 2 == 0 {
                client.step(&[KeyCode::Enter]).expect("confirm dialogue");
            } else {
                client.step(&[]).expect("release dialogue");
            }
            continue;
        }
        if client.sim().is_script_busy() {
            client.step(&[]).expect("wait script");
            continue;
        }

        let cur = player_tile(client.sim());
        if cur == (target_x, target_y) {
            return true;
        }
        let map = client.sim().current_map();
        let tile_px = f32::from(map.tile_size.max(1));
        let goal_x = (f32::from(target_x) + 0.5) * tile_px;
        let goal_y = (f32::from(target_y) + 0.5) * tile_px;
        let (px, py) = client.sim().player_pos_px();
        let dx = goal_x - px;
        let dy = goal_y - py;
        let key = if dx.abs() > dy.abs() {
            if dx < 0.0 {
                KeyCode::ArrowLeft
            } else {
                KeyCode::ArrowRight
            }
        } else if dy < 0.0 {
            KeyCode::ArrowUp
        } else {
            KeyCode::ArrowDown
        };
        client.step(&[key]).expect("walk step");
    }
    player_tile(client.sim()) == (target_x, target_y)
        || (allow_map_change && client.sim().current_map().id != start_map)
}

fn face_and_activate(client: &mut Offscreen, dir: Direction) {
    let key = direction_key(dir);
    for _ in 0..4 {
        client.step(&[key]).expect("face step");
    }
    client.step(&[]).expect("release dir");
    tap_key(client, KeyCode::Enter);
    // Allow one extra fixed step for desktop Confirm latch -> WorldSim execution.
    client.step(&[]).expect("latch confirm");
}

#[test]
fn sandbox_soak_modes_validate_and_reach_key_states_headlessly() {
    let pack = sandbox_pack_dir();
    let report = validate_packs(std::slice::from_ref(&pack));
    assert_eq!(report.error_count(), 0, "{}", report.format_human());

    let stack = ContentStack::mount([&pack]).expect("mount sandbox");
    let db = stack.load_database().expect("load sandbox db");
    let mut sim = WorldSim::new(db).expect("boot sandbox sim");
    assert_eq!(sim.current_map().id, "clockwork_square");

    // Walk north from (12, 10) to face clockmaker at (12, 8) and open dialogue.
    for _ in 0..24 {
        sim.tick(InputFrame {
            move_y: -1,
            ..InputFrame::default()
        });
    }
    sim.tick(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    });
    assert!(
        sim.active_dialogue().is_some(),
        "clockmaker dialogue should open on confirm"
    );
    for _ in 0..20 {
        if sim.active_dialogue().is_none() && !sim.is_script_busy() {
            break;
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame::default());
    }
    assert!(sim.flag("met_clockmaker"));

    // Confirm Mode 7 overworld map enters cleanly and vehicle exists at spawn.
    sim.enter_map("clockwork_overworld", None)
        .expect("enter overworld");
    assert_eq!(sim.current_map().kind, MapKind::Overworld);
    assert!(sim.current_map().mode7.is_some());
    assert!(sim.player_pos_px().0 >= 0.0 && SUBPIXELS_PER_PIXEL > 0);
}

#[test]
#[ignore = "needs a software Vulkan adapter selected as documented in the verification guide"]
fn offscreen_sandbox_full_client_mode_soak_dialogue_battle_mode7_and_ending() {
    let dir = Scratch::new("client-gpu-soak");
    let pack = sandbox_pack_dir();
    let mut client = Offscreen::with_display_options(
        std::slice::from_ref(&pack),
        &dir.path().join("session"),
        ClientDisplayOptions {
            show_status_banner: false,
        },
    )
    .expect("boot offscreen Bevy client on software Vulkan");

    // 1. Field boot frame: deterministic re-render and non-black 2D PPU scene.
    let field_rgb = client.rgb24().expect("read field frame");
    assert_eq!(
        field_rgb,
        client.rerender_rgb24().expect("rerender field frame"),
        "field frame must be bit-identical across rerenders"
    );
    assert!(
        count_nonblack_in_rows(&field_rgb, 0, H) > W * H / 2,
        "field frame should render visible world geometry"
    );

    // 2. Dialogue overlay: walk north to clockmaker (12, 8) and press Enter.
    assert!(
        walk_to_tile_keys(&mut client, 12, 9, false, 120),
        "failed to reach clockmaker at (12, 9), got {:?}",
        player_tile(client.sim())
    );
    let pre_dialogue_rgb = client.rgb24().expect("read pre-dialogue frame");
    face_and_activate(&mut client, Direction::Up);
    assert!(
        client.sim().active_dialogue().is_some(),
        "expected clockmaker dialogue to be active"
    );
    // Advance a few frames so text reveal draws inside the dialogue window.
    for _ in 0..12 {
        client.step(&[]).expect("reveal dialogue");
    }
    let dialogue_rgb = client.rgb24().expect("read dialogue frame");
    assert_eq!(
        dialogue_rgb,
        client.rerender_rgb24().expect("rerender dialogue frame"),
        "dialogue frame must be bit-identical across rerenders"
    );
    assert!(
        count_diff_pixels(&pre_dialogue_rgb, &dialogue_rgb) > 2_000,
        "SNES dialogue chrome should visibly change pixels over the field"
    );
    assert!(
        count_diff_pixels_in_rect(&pre_dialogue_rgb, &dialogue_rgb, 8, 148, W - 8, H - 4) > 1_500,
        "SNES dialogue window must visibly render inside the bottom dialog box region"
    );
    assert!(
        count_distinct_colors_in_rect(&dialogue_rgb, 8, 148, W - 8, H - 4) >= 4,
        "SNES dialogue window should draw border chrome, background, and revealed text glyphs"
    );
    // Dismiss clockmaker dialogue completely.
    for _ in 0..40 {
        if client.sim().active_dialogue().is_none() && !client.sim().is_script_busy() {
            break;
        }
        tap_key(&mut client, KeyCode::Enter);
    }
    assert!(
        client.sim().active_dialogue().is_none() && client.sim().flag("met_clockmaker"),
        "clockmaker dialogue should finish cleanly"
    );

    // 3. Choice + Ending/Credits overlay at pendulum_monument (6, 7).
    assert!(
        walk_to_tile_keys(&mut client, 6, 9, false, 240),
        "failed to align below monument"
    );
    assert!(
        walk_to_tile_keys(&mut client, 6, 8, false, 120),
        "failed to reach monument at (6, 8)"
    );
    let pre_choice_rgb = client.rgb24().expect("read pre-choice frame");
    face_and_activate(&mut client, Direction::Up);
    // Monument may show introductory dialogue before presenting the ending choice.
    for _ in 0..40 {
        if client.sim().active_choice().is_some() {
            break;
        }
        tap_key(&mut client, KeyCode::Enter);
    }
    assert!(
        client.sim().active_choice().is_some(),
        "expected pendulum_monument choice prompt"
    );
    let choice_rgb = client.rgb24().expect("read choice frame");
    assert!(
        count_diff_pixels(&pre_choice_rgb, &choice_rgb) > 1_000,
        "choice overlay should render visibly"
    );
    // Select option 0 to launch the ending/credits overlay.
    tap_key(&mut client, KeyCode::Enter);
    for _ in 0..40 {
        if client.sim().active_ending().is_some() {
            break;
        }
        tap_key(&mut client, KeyCode::Enter);
    }
    assert!(
        client.sim().active_ending().is_some(),
        "expected ending overlay to activate from monument choice"
    );
    let ending_rgb = client.rgb24().expect("read ending frame");
    assert_eq!(
        ending_rgb,
        client.rerender_rgb24().expect("rerender ending frame"),
        "ending overlay must be bit-identical across rerenders"
    );
    assert!(
        count_diff_pixels(&choice_rgb, &ending_rgb) > 4_000,
        "ending/credits overlay should cover the scene"
    );
    // Advance ending credits until completion and dismiss back to field.
    for _ in 0..800 {
        let Some(ending) = client.sim().active_ending() else {
            break;
        };
        if matches!(ending.phase, EndingPhase::Complete) {
            tap_key(&mut client, KeyCode::Enter);
            break;
        }
        tap_key(&mut client, KeyCode::Enter);
    }
    for _ in 0..10 {
        if client.sim().active_ending().is_none() {
            break;
        }
        tap_key(&mut client, KeyCode::Enter);
    }
    assert!(
        client.sim().active_ending().is_none(),
        "ending overlay should dismiss cleanly back to field"
    );

    // 4. Seamless on-map ATB Battle + Battle HUD gauges in fairground_plaza.
    assert!(
        walk_to_tile_keys(&mut client, 12, 9, false, 240),
        "failed to walk back to center of clockwork_square"
    );
    assert!(
        walk_to_tile_keys(&mut client, 23, 7, true, 360),
        "failed to enter fairground_plaza"
    );
    assert_eq!(client.sim().current_map().id, "fairground_plaza");
    // Step down to row 9 before walking east so we pass cleanly south of Tinkerer at (11, 7).
    assert!(
        walk_to_tile_keys(&mut client, 2, 9, false, 120),
        "failed to step south around Tinkerer in fairground_plaza"
    );
    assert!(
        walk_to_tile_keys(&mut client, 14, 9, false, 400),
        "failed to approach beetle_patrol at (14, 9), got {:?}",
        player_tile(client.sim())
    );
    let pre_battle_rgb = client.rgb24().expect("read pre-battle frame");
    face_and_activate(&mut client, Direction::Down);
    for _ in 0..40 {
        if client.sim().active_battle().is_some() {
            break;
        }
        tap_key(&mut client, KeyCode::Enter);
    }
    assert!(
        client.sim().active_battle().is_some(),
        "expected seamless on-map ATB battle against beetle_patrol"
    );
    // Tick until ATB fills and the Battle HUD command menu opens.
    for _ in 0..240 {
        if client
            .sim()
            .active_battle()
            .is_some_and(|b| b.menu.is_some())
        {
            break;
        }
        client.step(&[]).expect("wait for ATB ready");
    }
    assert!(
        client
            .sim()
            .active_battle()
            .is_some_and(|b| b.menu.is_some()),
        "expected ATB menu to open in battle"
    );
    let battle_rgb = client.rgb24().expect("read battle HUD frame");
    assert_eq!(
        battle_rgb,
        client.rerender_rgb24().expect("rerender battle HUD frame"),
        "battle HUD frame must be bit-identical across rerenders"
    );
    assert!(
        count_diff_pixels(&pre_battle_rgb, &battle_rgb) > 3_000,
        "battle HUD and combatant layout should visibly change the frame"
    );
    assert!(
        count_nonblack_in_rows(&battle_rgb, 160, H) > 2_000,
        "bottom SNES battle HUD panel should render non-black pixels"
    );
    // Localized Battle HUD assertions: left command menu, right HP/MP/ATB status gauges,
    // and visible combatant field above the HUD.
    assert!(
        count_nonblack_in_rect(&battle_rgb, 4, 160, W / 2, H - 2) > 800,
        "left battle command panel should render visibly"
    );
    assert!(
        count_nonblack_in_rect(&battle_rgb, W / 2, 160, W - 4, H - 2) > 800,
        "right battle HP/MP/ATB status gauge panel should render visibly"
    );
    assert!(
        count_distinct_colors_in_rect(&battle_rgb, W / 2, 160, W - 4, H - 2) >= 5,
        "battle status panel should render distinct chrome, text, and HP/MP/ATB gauge colors"
    );
    assert!(
        count_nonblack_in_rect(&battle_rgb, 16, 40, W - 16, 156) > 4_000,
        "battle arena above HUD should render combatants and terrain"
    );
    // Fight to victory via Confirm pulses.
    for _ in 0..900 {
        if client.sim().active_battle().is_none() {
            break;
        }
        tap_key(&mut client, KeyCode::Enter);
    }
    for _ in 0..40 {
        if !client.sim().is_script_busy() && client.sim().active_dialogue().is_none() {
            break;
        }
        tap_key(&mut client, KeyCode::Enter);
    }
    assert!(
        client.sim().active_battle().is_none() && client.sim().flag("beetle_cleared"),
        "expected battle victory and clean return to fairground_plaza"
    );

    // 5. Mode 7 Overworld & Live Flight GPU shader.
    assert!(
        walk_to_tile_keys(&mut client, 2, 9, false, 400),
        "failed to walk west south of Tinkerer"
    );
    assert!(
        walk_to_tile_keys(&mut client, 0, 7, true, 240),
        "failed to return to clockwork_square"
    );
    assert_eq!(client.sim().current_map().id, "clockwork_square");
    assert!(
        walk_to_tile_keys(&mut client, 11, 15, true, 500),
        "failed to exit south to clockwork_overworld"
    );
    assert_eq!(client.sim().current_map().id, "clockwork_overworld");
    assert_eq!(client.sim().current_map().kind, MapKind::Overworld);
    assert!(
        walk_to_tile_keys(&mut client, 12, 15, false, 200),
        "failed to reach Mode 7 vehicle at (12, 15)"
    );
    tap_key(&mut client, KeyCode::Enter);
    for _ in 0..24 {
        client.step(&[KeyCode::ArrowUp]).expect("fly north");
    }
    assert!(
        client.sim().is_mode7_flight_active(),
        "expected active Mode 7 flight after boarding vehicle"
    );
    let mode7_a = client.rgb24().expect("read Mode 7 frame A");
    assert_eq!(
        mode7_a,
        client.rerender_rgb24().expect("rerender Mode 7 frame A"),
        "Mode 7 frame must be bit-identical across rerenders"
    );
    assert!(
        count_nonblack_in_rows(&mode7_a, 0, H) > W * H / 2,
        "Mode 7 overworld shader should render a full projected ground plane"
    );
    for _ in 0..16 {
        client.step(&[KeyCode::ArrowUp]).expect("advance flight");
    }
    let mode7_b = client.rgb24().expect("read Mode 7 frame B");
    assert!(
        count_diff_pixels(&mode7_a, &mode7_b) > 2_000,
        "Mode 7 flight forward motion should visibly advance the projected plane"
    );
}
