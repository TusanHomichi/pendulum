use pendulum_core::mode7::FlightPhase;
use pendulum_core::sim::WindPhase;
use pendulum_core::sim::types::SUBPIXELS_PER_PIXEL;
use pendulum_core::{Direction, GameDatabase, InputFrame, WorldSim};
use pendulum_schema::{
    FlagDef, MapDef, MapKind, MapSpawn, Mode7Config, SpawnAnchor, TileZone, WindHazardConfig,
};

use crate::campaign_systems_model_check::{CODE_ORG, NMI_ORG, build_wai_boot, load_sandbox_db};
use crate::cpu::CpuError;
use crate::model_check::{
    DEFAULT_FRAME_MAX_STEPS, ModelCheckMismatch, ModelCheckReport, SnesOracle,
};
use crate::synth::{Asm65816, build_hirom_4mb};

// Suite C WRAM ($7E1500..$7E150E)
const OW_MODE_ADDR: u32 = 0x7E_1500;
const OW_DIR_ADDR: u32 = 0x7E_1501;
const OW_TICKS_ADDR: u32 = 0x7E_1502;
const OW_SHELTERED_ADDR: u32 = 0x7E_1503;
const OW_CALM_FLAG_ADDR: u32 = 0x7E_1504;
const OW_TRIGGER_ADDR: u32 = 0x7E_1505;
const OW_X_SUBPX_ADDR: u32 = 0x7E_1506;
const OW_Y_SUBPX_ADDR: u32 = 0x7E_1508;
const OW_OUT_PHASE_ADDR: u32 = 0x7E_150A;
const OW_OUT_PHASE_TICKS_ADDR: u32 = 0x7E_150B;
const OW_OUT_SLIPS_ADDR: u32 = 0x7E_150D;

/// Mode 7 overworld toroidal wrap and wind-hazard cycle 65C816 model-check case compared across synthetic WRAM and `WorldSim`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverworldHazardCase {
    pub label: String,
    pub is_wind_hazard: bool,
    pub facing: Direction,
    pub start_tile: (u16, u16),
    pub ticks: u8,
    pub calm_flag: bool,
}

/// Builds a clean-room 4 MiB synthetic HiROM implementing Mode 7 toroidal wrap and wind-hazard cycle rules on 65C816.
pub fn build_overworld_hazard_model_test_rom() -> Vec<u8> {
    let boot_bytes = build_wai_boot();
    let mut nmi = Asm65816::new(NMI_ORG);

    nmi.op_u8(0xE2, 0x20); // SEP #$20
    nmi.op_u24(0xAF, OW_TRIGGER_ADDR);
    nmi.branch(0xD0, "run_eval");
    nmi.jmp_abs_label("nmi_end");

    nmi.label("run_eval");
    nmi.op_u8(0xA9, 0);
    nmi.op_u24(0x8F, OW_TRIGGER_ADDR);
    nmi.op_u24(0xAF, OW_TICKS_ADDR);
    nmi.op_u8(0x85, 0x30); // tick counter in DP $30

    nmi.op_u24(0xAF, OW_MODE_ADDR);
    nmi.branch(0xF0, "mode_toroidal");
    nmi.jmp_abs_label("mode_wind_init");

    // Mode 0: Toroidal wrap step over 16x16 tiles (4096 subpx) at +/-48 subpx/tick.
    nmi.label("mode_toroidal");
    nmi.op_u8(0xA5, 0x30);
    nmi.branch(0xD0, "toroidal_step");
    nmi.jmp_abs_label("nmi_end");
    nmi.label("toroidal_step");
    nmi.op_u24(0xAF, OW_DIR_ADDR);
    nmi.branch(0xD0, "step_east");

    // North: y = (y - 48) mod 4096
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u24(0xAF, OW_Y_SUBPX_ADDR);
    nmi.op_u16(0xC9, 48);
    nmi.branch(0xB0, "north_direct");
    nmi.op(0x18);
    nmi.op_u16(0x69, 4096 - 48);
    nmi.branch(0x80, "store_y_step");
    nmi.label("north_direct");
    nmi.op(0x38);
    nmi.op_u16(0xE9, 48);
    nmi.label("store_y_step");
    nmi.op_u24(0x8F, OW_Y_SUBPX_ADDR);
    nmi.jmp_abs_label("toroidal_next");

    // East: x = (x + 48) mod 4096
    nmi.label("step_east");
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u24(0xAF, OW_X_SUBPX_ADDR);
    nmi.op(0x18);
    nmi.op_u16(0x69, 48);
    nmi.op_u16(0xC9, 4096);
    nmi.branch(0x90, "store_x_step");
    nmi.op(0x38);
    nmi.op_u16(0xE9, 4096);
    nmi.label("store_x_step");
    nmi.op_u24(0x8F, OW_X_SUBPX_ADDR);

    nmi.label("toroidal_next");
    nmi.op_u8(0xE2, 0x20);
    nmi.op_u8(0xA5, 0x30);
    nmi.op(0x38);
    nmi.op_u8(0xE9, 1);
    nmi.op_u8(0x85, 0x30);
    nmi.jmp_abs_label("mode_toroidal");

    // Mode 1: Wind hazard init (Calm=0, phase_ticks=2, slips=0).
    nmi.label("mode_wind_init");
    nmi.op_u8(0xA9, 0);
    nmi.op_u24(0x8F, OW_OUT_PHASE_ADDR);
    nmi.op_u24(0x8F, OW_OUT_SLIPS_ADDR);
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u16(0xA9, 2);
    nmi.op_u24(0x8F, OW_OUT_PHASE_TICKS_ADDR);
    nmi.op_u8(0xE2, 0x20);

    nmi.label("wind_loop");
    nmi.op_u8(0xA5, 0x30);
    nmi.branch(0xD0, "wind_tick");
    nmi.jmp_abs_label("nmi_end");

    nmi.label("wind_tick");
    nmi.op_u24(0xAF, OW_CALM_FLAG_ADDR);
    nmi.branch(0xF0, "wind_not_suppressed");
    nmi.op_u8(0xA9, 0);
    nmi.op_u24(0x8F, OW_OUT_PHASE_ADDR);
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u16(0xA9, 2);
    nmi.op_u24(0x8F, OW_OUT_PHASE_TICKS_ADDR);
    nmi.op_u8(0xE2, 0x20);
    nmi.jmp_abs_label("wind_next");

    // Push +32 subpx when phase == Gusting (2) && sheltered == 0.
    nmi.label("wind_not_suppressed");
    nmi.op_u24(0xAF, OW_OUT_PHASE_ADDR);
    nmi.op_u8(0xC9, 2);
    nmi.branch(0xD0, "wind_advance_timer");
    nmi.op_u24(0xAF, OW_SHELTERED_ADDR);
    nmi.branch(0xD0, "wind_advance_timer");
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u24(0xAF, OW_Y_SUBPX_ADDR);
    nmi.op(0x18);
    nmi.op_u16(0x69, 32);
    nmi.op_u24(0x8F, OW_Y_SUBPX_ADDR);
    nmi.op_u8(0xE2, 0x20);

    // Advance phase timer (Calm(2) -> Warning(2) -> Gusting(4) -> Calm(2)).
    nmi.label("wind_advance_timer");
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u24(0xAF, OW_OUT_PHASE_TICKS_ADDR);
    nmi.op_u16(0xC9, 2);
    nmi.branch(0x90, "wind_phase_switch"); // == 1 -> transition
    nmi.op(0x38);
    nmi.op_u16(0xE9, 1);
    nmi.op_u24(0x8F, OW_OUT_PHASE_TICKS_ADDR);
    nmi.op_u8(0xE2, 0x20);
    nmi.jmp_abs_label("wind_check_slip");

    nmi.label("wind_phase_switch");
    nmi.op_u8(0xE2, 0x20);
    nmi.op_u24(0xAF, OW_OUT_PHASE_ADDR);
    nmi.branch(0xF0, "to_warning");
    nmi.op_u8(0xC9, 1);
    nmi.branch(0xF0, "to_gusting");
    // Gusting -> Calm (2 ticks)
    nmi.op_u8(0xA9, 0);
    nmi.op_u24(0x8F, OW_OUT_PHASE_ADDR);
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u16(0xA9, 2);
    nmi.op_u24(0x8F, OW_OUT_PHASE_TICKS_ADDR);
    nmi.op_u8(0xE2, 0x20);
    nmi.jmp_abs_label("wind_check_slip");

    nmi.label("to_warning");
    nmi.op_u8(0xA9, 1);
    nmi.op_u24(0x8F, OW_OUT_PHASE_ADDR);
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u16(0xA9, 2);
    nmi.op_u24(0x8F, OW_OUT_PHASE_TICKS_ADDR);
    nmi.op_u8(0xE2, 0x20);
    nmi.jmp_abs_label("wind_check_slip");

    nmi.label("to_gusting");
    nmi.op_u8(0xA9, 2);
    nmi.op_u24(0x8F, OW_OUT_PHASE_ADDR);
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u16(0xA9, 4);
    nmi.op_u24(0x8F, OW_OUT_PHASE_TICKS_ADDR);
    nmi.op_u8(0xE2, 0x20);

    // Slip zone at y >= 512 resets to y = 384 and increments slips.
    nmi.label("wind_check_slip");
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u24(0xAF, OW_Y_SUBPX_ADDR);
    nmi.op_u16(0xC9, 512);
    nmi.branch(0x90, "wind_no_slip");
    nmi.op_u16(0xA9, 384);
    nmi.op_u24(0x8F, OW_Y_SUBPX_ADDR);
    nmi.op_u8(0xE2, 0x20);
    nmi.op_u24(0xAF, OW_OUT_SLIPS_ADDR);
    nmi.op(0x18);
    nmi.op_u8(0x69, 1);
    nmi.op_u24(0x8F, OW_OUT_SLIPS_ADDR);
    nmi.branch(0x80, "wind_next");

    nmi.label("wind_no_slip");
    nmi.op_u8(0xE2, 0x20);

    nmi.label("wind_next");
    nmi.op_u8(0xA5, 0x30);
    nmi.op(0x38);
    nmi.op_u8(0xE9, 1);
    nmi.op_u8(0x85, 0x30);
    nmi.jmp_abs_label("wind_loop");

    nmi.label("nmi_end");
    nmi.op_u16(0xAD, 0x4210);
    nmi.op(0x40);

    let nmi_bytes = nmi.finish();
    build_hirom_4mb(
        "PENDULUM OVERWORLD",
        &[(CODE_ORG, &boot_bytes), (NMI_ORG, &nmi_bytes)],
        CODE_ORG,
        NMI_ORG,
    )
}

/// Returns 7 Mode 7 toroidal wrap and wind-hazard cycle 65C816 model-check cases.
pub fn default_overworld_hazard_cases() -> Vec<OverworldHazardCase> {
    vec![
        OverworldHazardCase {
            label: "toroidal_north_wrap".to_string(),
            is_wind_hazard: false,
            facing: Direction::Up,
            start_tile: (0, 0),
            ticks: 4,
            calm_flag: false,
        },
        OverworldHazardCase {
            label: "toroidal_east_wrap".to_string(),
            is_wind_hazard: false,
            facing: Direction::Right,
            start_tile: (15, 0),
            ticks: 4,
            calm_flag: false,
        },
        OverworldHazardCase {
            label: "wind_calm_to_warning".to_string(),
            is_wind_hazard: true,
            facing: Direction::Down,
            start_tile: (3, 1),
            ticks: 2,
            calm_flag: false,
        },
        OverworldHazardCase {
            label: "wind_gust_pushes_unsheltered".to_string(),
            is_wind_hazard: true,
            facing: Direction::Down,
            start_tile: (3, 1),
            ticks: 6,
            calm_flag: false,
        },
        OverworldHazardCase {
            label: "wind_gust_triggers_cliff_slip_reset".to_string(),
            is_wind_hazard: true,
            facing: Direction::Down,
            start_tile: (3, 1),
            ticks: 8,
            calm_flag: false,
        },
        OverworldHazardCase {
            label: "wind_sheltered_zero_push".to_string(),
            is_wind_hazard: true,
            facing: Direction::Down,
            start_tile: (1, 1),
            ticks: 6,
            calm_flag: false,
        },
        OverworldHazardCase {
            label: "wind_calm_flag_suppresses_cycle".to_string(),
            is_wind_hazard: true,
            facing: Direction::Down,
            start_tile: (3, 1),
            ticks: 6,
            calm_flag: true,
        },
    ]
}

fn facing_name(dir: Direction) -> &'static str {
    match dir {
        Direction::Up => "up",
        Direction::Down => "down",
        Direction::Left => "left",
        Direction::Right => "right",
    }
}

fn eval_core_overworld_hazard(
    base_db: &GameDatabase,
    case: &OverworldHazardCase,
) -> (i32, i32, u8, u16, u8) {
    let mut db = base_db.clone();
    db.maps.clear();
    db.scripts.clear();
    db.flags.insert(
        "wind_calmed".to_string(),
        FlagDef {
            description: "Wind calmed".to_string(),
            default_value: false,
            legacy_address: None,
        },
    );

    if case.is_wind_hazard {
        let spawns = vec![
            MapSpawn {
                id: "default".to_string(),
                tile_x: 3,
                tile_y: 1,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            },
            MapSpawn {
                id: "shelter".to_string(),
                tile_x: 1,
                tile_y: 1,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            },
        ];
        db.maps.insert(
            "wind_ridge".to_string(),
            MapDef {
                id: "wind_ridge".to_string(),
                name: "Wind Ridge".to_string(),
                width: 8,
                height: 8,
                tile_size: 16,
                bottom_blank_rows: 0,
                kind: MapKind::Interior,
                era: None,
                mode7: None,
                wind_hazard: Some(WindHazardConfig {
                    calm_ticks: 2,
                    warning_ticks: 2,
                    gust_ticks: 4,
                    push_x_subpx: 0,
                    push_y_subpx: 32,
                    calm_flag: Some("wind_calmed".to_string()),
                    shelter_zones: vec![TileZone {
                        id: "alcove".to_string(),
                        tile_x: 1,
                        tile_y: 1,
                        width: 1,
                        height: 1,
                    }],
                    slip_zones: vec![TileZone {
                        id: "ledge".to_string(),
                        tile_x: 3,
                        tile_y: 2,
                        width: 1,
                        height: 1,
                    }],
                    slip_reset_spawn: Some("default".to_string()),
                    slip_reset_map: None,
                }),
                hdma: None,
                tileset: None,
                palette: None,
                music: None,
                script: None,
                tile_animations: Vec::new(),
                tile_copy: None,
                layers: Vec::new(),
                collision: vec![false; 64],
                spawns,
                exits: Vec::new(),
                actors: Vec::new(),
            },
        );
        db.entry_map = "wind_ridge".to_string();
        db.entry_spawn = Some(if case.start_tile == (1, 1) {
            "shelter".to_string()
        } else {
            "default".to_string()
        });

        let mut sim = WorldSim::new(db).expect("boot wind hazard sim");
        if case.calm_flag {
            let mut save = sim.to_save_data();
            save.flags.insert("wind_calmed".to_string(), true);
            sim.restore_save(&save).expect("restore wind_calmed");
        }
        for _ in 0..case.ticks {
            sim.tick(InputFrame::default());
        }
        let state = sim.wind_hazard().expect("wind hazard active");
        let phase_code = match state.phase {
            WindPhase::Calm => 0,
            WindPhase::Warning => 1,
            WindPhase::Gusting => 2,
        };
        let (_, py) = sim.player_pos_px();
        let y_subpx = (py * SUBPIXELS_PER_PIXEL as f32).round() as i32;
        (
            0,
            y_subpx,
            phase_code,
            state.phase_ticks_remaining,
            state.slip_count.min(255) as u8,
        )
    } else {
        db.maps.insert(
            "overworld_16".to_string(),
            MapDef {
                id: "overworld_16".to_string(),
                name: "Mode7 Overworld".to_string(),
                width: 16,
                height: 16,
                tile_size: 16,
                bottom_blank_rows: 0,
                kind: MapKind::Overworld,
                era: None,
                mode7: Some(Mode7Config {
                    wrap_edges: true,
                    vehicle_spawn: Some([case.start_tile.0, case.start_tile.1]),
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
                collision: vec![false; 256],
                spawns: vec![MapSpawn {
                    id: "default".to_string(),
                    tile_x: case.start_tile.0,
                    tile_y: case.start_tile.1,
                    facing: facing_name(case.facing).to_string(),
                    anchor: SpawnAnchor::Center,
                }],
                exits: Vec::new(),
                actors: Vec::new(),
            },
        );
        db.entry_map = "overworld_16".to_string();
        db.entry_spawn = Some("default".to_string());

        let mut sim = WorldSim::new(db).expect("boot overworld sim");
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        while sim
            .overworld_flight()
            .is_some_and(|f| f.phase != FlightPhase::Cruising)
        {
            sim.tick(InputFrame::default());
        }
        for _ in 0..case.ticks {
            sim.tick(InputFrame {
                move_y: -1,
                ..InputFrame::default()
            });
        }
        let flight = sim.overworld_flight().expect("flight active");
        (flight.craft_x_subpx, flight.craft_y_subpx, 0, 0, 0)
    }
}

/// Evaluates Mode 7 toroidal wrap and wind-hazard cycle rules across synthetic 65C816 WRAM and `WorldSim`.
pub fn run_overworld_hazard_model_check(
    oracle: &mut SnesOracle,
    cases: &[OverworldHazardCase],
) -> Result<ModelCheckReport, CpuError> {
    let base_db = load_sandbox_db();
    let mut report = ModelCheckReport {
        frames_checked: 0,
        checks_passed: 0,
        mismatches: Vec::new(),
    };

    for case in cases {
        let start_x = ((i32::from(case.start_tile.0) * 16 + 8) * SUBPIXELS_PER_PIXEL) as u16;
        let start_y = ((i32::from(case.start_tile.1) * 16 + 8) * SUBPIXELS_PER_PIXEL) as u16;
        let dir_code = u8::from(case.facing == Direction::Right);
        let sheltered = u8::from(case.is_wind_hazard && case.start_tile == (1, 1));

        oracle
            .bus_mut()
            .write_u8(OW_MODE_ADDR, u8::from(case.is_wind_hazard));
        oracle.bus_mut().write_u8(OW_DIR_ADDR, dir_code);
        oracle.bus_mut().write_u8(OW_TICKS_ADDR, case.ticks);
        oracle.bus_mut().write_u8(OW_SHELTERED_ADDR, sheltered);
        oracle
            .bus_mut()
            .write_u8(OW_CALM_FLAG_ADDR, u8::from(case.calm_flag));
        oracle.bus_mut().write_u16(OW_X_SUBPX_ADDR, start_x);
        oracle.bus_mut().write_u16(OW_Y_SUBPX_ADDR, start_y);
        oracle.bus_mut().write_u8(OW_TRIGGER_ADDR, 1);

        oracle.step_frame(0, DEFAULT_FRAME_MAX_STEPS)?;

        let core = eval_core_overworld_hazard(&base_db, case);
        if case.is_wind_hazard {
            let o_phase = oracle.bus().peek_u8(OW_OUT_PHASE_ADDR);
            let o_ticks = oracle.bus().peek_u16(OW_OUT_PHASE_TICKS_ADDR);
            let o_slips = oracle.bus().peek_u8(OW_OUT_SLIPS_ADDR);
            let o_y = i32::from(oracle.bus().peek_u16(OW_Y_SUBPX_ADDR));
            if o_phase == core.2 && o_ticks == core.3 && o_slips == core.4 && o_y == core.1 {
                report.checks_passed += 1;
            } else {
                if o_phase != core.2 || o_ticks != core.3 || o_slips != core.4 {
                    report.mismatches.push(ModelCheckMismatch::BattleOutcome {
                        case_label: format!("{}_state", case.label),
                        oracle_kind: o_phase ^ o_slips,
                        core_kind: core.2 ^ core.4,
                    });
                }
                if o_y != core.1 {
                    report.mismatches.push(ModelCheckMismatch::PlayerPosition {
                        frame: usize::from(case.ticks),
                        oracle_px: (0, o_y),
                        core_px: (0, core.1),
                    });
                }
            }
        } else {
            let o_x = i32::from(oracle.bus().peek_u16(OW_X_SUBPX_ADDR));
            let o_y = i32::from(oracle.bus().peek_u16(OW_Y_SUBPX_ADDR));
            if o_x == core.0 && o_y == core.1 {
                report.checks_passed += 1;
            } else {
                report.mismatches.push(ModelCheckMismatch::PlayerPosition {
                    frame: usize::from(case.ticks),
                    oracle_px: (o_x, o_y),
                    core_px: (core.0, core.1),
                });
            }
        }
        report.frames_checked += 1;
    }

    Ok(report)
}
