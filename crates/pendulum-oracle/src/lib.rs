mod battle_driver;
pub mod bus;
pub mod campaign_model_check;
pub mod campaign_runner;
pub mod campaign_systems_model_check;
pub mod capture;
pub mod checkpoint;
pub mod cpu;
pub mod lockstep;
pub mod memory_map;
pub mod model_check;
pub mod overworld_hazard_model_check;
pub mod playthrough;
mod playthrough_tiles;
mod retail_chapters;
mod retail_chapters_endgame;
mod retail_chapters_late;
mod retail_chapters_mid;
pub mod synth;

pub use bus::{
    JOY_A, JOY_B, JOY_DOWN, JOY_L, JOY_LEFT, JOY_R, JOY_RIGHT, JOY_SELECT, JOY_START, JOY_UP,
    JOY_X, JOY_Y, SRAM_SIZE, STORY_FLAGS_BASE, SnesBus, WRAM_SIZE,
};
pub use campaign_model_check::{
    BossPhaseCase, CampaignModelCheckSummary, build_boss_phase_model_test_rom,
    default_boss_phase_cases, extended_battle_math_cases, run_boss_phase_model_check,
    run_campaign_model_self_test,
};
pub use campaign_runner::{
    CampaignChaptersReport, ChapterMode, ChapterResult, run_campaign_chapters,
    run_campaign_chapters_with_mounted,
};
pub use campaign_systems_model_check::{
    EndingResolutionCase, EnemyAiModelCase, build_ending_model_test_rom,
    build_enemy_ai_model_test_rom, default_ending_resolution_cases, default_enemy_ai_model_cases,
    run_ending_resolution_model_check, run_enemy_ai_model_check,
};
pub use checkpoint::{
    CheckpointCharacter, CheckpointDivergence, CheckpointError, CheckpointReport,
    CheckpointSnapshot, CheckpointTolerance, SRAM_DUMP_SIZE, WRAM_DUMP_SIZE,
    checkpoint_from_save_data, checkpoint_from_world_sim, compare_checkpoints,
    parse_sram_slot_checkpoint, parse_wram_checkpoint,
};
pub use cpu::{Cpu65816, CpuError};
pub use lockstep::{
    DeterminismLockstepReport, LockstepBackendError, LockstepModelReport, LockstepObservationError,
    SnesOracleBackend, WorldSimBackend, run_self_determinism_lockstep, run_world_lockstep,
};
pub use memory_map::{
    BattleMathMemoryMap, FlagBinding, OracleMemoryMap, input_frame_to_snes_joypad,
};
pub use model_check::{
    BattleMathCase, DEFAULT_BOOT_MAX_STEPS, DEFAULT_FRAME_MAX_STEPS, ModelCheckMismatch,
    ModelCheckReport, ModelCheckTolerance, NTSC_FRAME_MASTER_CLOCKS, SnesOracle,
    run_battle_math_model_check, run_world_model_check,
};
pub use overworld_hazard_model_check::{
    OverworldHazardCase, build_overworld_hazard_model_test_rom, default_overworld_hazard_cases,
    run_overworld_hazard_model_check,
};
pub use playthrough::{
    CampaignPlaythroughReport, EraVerificationSummary, verify_campaign_playthrough,
    verify_campaign_playthrough_with_mounted,
};
pub use synth::{
    battle_math_memory_map, build_battle_math_test_rom, build_synthetic_world_sim,
    build_world_model_test_rom, default_battle_math_cases, default_world_model_inputs,
    run_builtin_self_test,
};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use pendulum_core::InputFrame;

    use super::*;

    #[test]
    fn synthetic_world_model_check_passes_lockstep_against_pendulum_core() {
        let (world_report, _) = run_builtin_self_test().expect("self-test");
        assert!(world_report.is_clean(), "{}", world_report.format_summary());
        assert_eq!(world_report.frames_checked, 120);
        assert_eq!(world_report.checks_passed, 240);
    }

    #[test]
    fn synthetic_battle_math_model_check_passes_all_elements_affinities_and_mitigations() {
        let (_, battle_report) = run_builtin_self_test().expect("self-test");
        assert!(
            battle_report.is_clean(),
            "{}",
            battle_report.format_summary()
        );
        assert_eq!(
            battle_report.frames_checked,
            default_battle_math_cases().len()
        );
        assert_eq!(
            battle_report.checks_passed,
            default_battle_math_cases().len()
        );
    }

    #[test]
    fn synthetic_model_check_harness_detects_flag_position_and_damage_divergences() {
        let mut world_oracle = SnesOracle::from_hirom_bytes(build_world_model_test_rom());
        world_oracle.boot(DEFAULT_FRAME_MAX_STEPS).expect("boot");
        let (mut world_sim, mem_map) = build_synthetic_world_sim();

        // Corrupt oracle player_x WRAM and flip flag mismatch before comparing one idle frame.
        world_oracle.bus_mut().write_u16(0x7E_0200, 999);
        world_oracle.bus_mut().write_u8(0x7F_0010, 0x01);
        let div_world = run_world_model_check(
            &mut world_oracle,
            &mut world_sim,
            &mem_map,
            &[InputFrame::default()],
            ModelCheckTolerance::default(),
            DEFAULT_FRAME_MAX_STEPS,
        )
        .expect("run");
        assert!(!div_world.is_clean());
        assert!(
            div_world
                .mismatches
                .iter()
                .any(|m| matches!(m, ModelCheckMismatch::PlayerPosition { .. }))
        );
        assert!(
            div_world
                .mismatches
                .iter()
                .any(|m| matches!(m, ModelCheckMismatch::StoryFlag { .. }))
        );

        // Corrupt battle math case against a model whose defense disagrees.
        let mut battle_oracle = SnesOracle::from_hirom_bytes(build_battle_math_test_rom());
        battle_oracle.boot(DEFAULT_FRAME_MAX_STEPS).expect("boot");
        // Write a battle ROM where no NMI computes (force 0 outcome/amount) so BattleDamage/Outcome mismatch fires.
        let mut broken = SnesOracle::from_hirom_bytes(build_world_model_test_rom());
        broken.boot(DEFAULT_FRAME_MAX_STEPS).expect("boot");
        let bad_cases = vec![default_battle_math_cases()[5].clone()]; // fire_immune => core wants kind 1 (Immune), broken outputs 0
        let div_outcome = run_battle_math_model_check(
            &mut broken,
            &bad_cases,
            &battle_math_memory_map(),
            ModelCheckTolerance::default(),
            DEFAULT_FRAME_MAX_STEPS,
        )
        .expect("run");
        assert!(
            div_outcome
                .mismatches
                .iter()
                .any(|m| matches!(m, ModelCheckMismatch::BattleOutcome { .. }))
        );

        let wrong_dmg_cases = vec![default_battle_math_cases()[0].clone()]; // physical_normal => kind 0, amount 42; broken outputs 0
        let div_damage = run_battle_math_model_check(
            &mut broken,
            &wrong_dmg_cases,
            &battle_math_memory_map(),
            ModelCheckTolerance::default(),
            DEFAULT_FRAME_MAX_STEPS,
        )
        .expect("run");
        assert!(
            div_damage
                .mismatches
                .iter()
                .any(|m| matches!(m, ModelCheckMismatch::BattleDamage { .. }))
        );
    }

    #[test]
    fn synthetic_battle_math_model_check_preserves_full_width_u32_damage_above_16bit() {
        let mut battle_oracle = SnesOracle::from_hirom_bytes(build_battle_math_test_rom());
        battle_oracle.boot(DEFAULT_BOOT_MAX_STEPS).expect("boot");

        let high_power_cases = vec![
            BattleMathCase {
                label: "power_30000_normal".to_string(),
                attacker_power: 30_000,
                target_defense: 100,
                element: pendulum_schema::Element::Physical,
                affinity: pendulum_schema::ElementAffinity::Normal,
                protect: false,
                barrier: false,
                core_protected: false,
            },
            BattleMathCase {
                label: "power_65535_weak".to_string(),
                attacker_power: 65_535,
                target_defense: 0,
                element: pendulum_schema::Element::Lightning,
                affinity: pendulum_schema::ElementAffinity::Weak,
                protect: false,
                barrier: false,
                core_protected: false,
            },
            BattleMathCase {
                label: "power_65535_absorb".to_string(),
                attacker_power: 65_535,
                target_defense: 500,
                element: pendulum_schema::Element::Shadow,
                affinity: pendulum_schema::ElementAffinity::Absorb,
                protect: false,
                barrier: false,
                core_protected: false,
            },
            BattleMathCase {
                label: "power_40000_protect_core".to_string(),
                attacker_power: 40_000,
                target_defense: 1_000,
                element: pendulum_schema::Element::Physical,
                affinity: pendulum_schema::ElementAffinity::Normal,
                protect: true,
                barrier: false,
                core_protected: true,
            },
        ];

        let report = run_battle_math_model_check(
            &mut battle_oracle,
            &high_power_cases,
            &battle_math_memory_map(),
            ModelCheckTolerance::default(),
            DEFAULT_FRAME_MAX_STEPS,
        )
        .expect("run high power battle math");
        assert!(report.is_clean(), "{}", report.format_summary());
        assert_eq!(report.checks_passed, 4);
    }

    #[test]
    fn oracle_is_strictly_dev_only_and_excluded_from_shipped_crates() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for shipped in [
            "pendulum-client",
            "pendulum-core",
            "pendulum-schema",
            "pendulum-importer",
            "pendulum-audio",
        ] {
            let cargo_toml =
                fs::read_to_string(root.join("crates").join(shipped).join("Cargo.toml"))
                    .expect("read crate Cargo.toml");
            assert!(
                !cargo_toml.contains("pendulum-oracle"),
                "shipped crate {shipped} must never depend on pendulum-oracle"
            );
            if shipped == "pendulum-core" {
                assert!(
                    !cargo_toml.contains("bevy"),
                    "pendulum-core must stay Bevy-free"
                );
            }
        }
    }

    fn build_minimal_4mb_hirom(reset_code: &[u8], nmi_code: &[u8]) -> Vec<u8> {
        let mut rom = vec![0u8; pendulum_importer::HIROM_4MB_SIZE];
        rom[0x8000..0x8000 + reset_code.len()].copy_from_slice(reset_code);
        rom[0x8400..0x8400 + nmi_code.len()].copy_from_slice(nmi_code);
        rom[0xFFFC..0xFFFE].copy_from_slice(&0x8000u16.to_le_bytes());
        rom[0xFFEA..0xFFEC].copy_from_slice(&0x8400u16.to_le_bytes());
        rom[0xFFFA..0xFFFC].copy_from_slice(&0x8400u16.to_le_bytes());
        rom
    }

    fn push_frames(inputs: &mut Vec<InputFrame>, count: usize, proto: InputFrame) {
        for _ in 0..count {
            inputs.push(proto);
        }
    }

    fn assert_world_activation_case(label: &str, inputs: &[InputFrame], expected_flag: bool) {
        let mut oracle = SnesOracle::from_hirom_bytes(build_world_model_test_rom());
        oracle.boot(DEFAULT_BOOT_MAX_STEPS).expect("boot");
        let (mut sim, mem_map) = build_synthetic_world_sim();
        let report = run_world_model_check(
            &mut oracle,
            &mut sim,
            &mem_map,
            inputs,
            ModelCheckTolerance::default(),
            DEFAULT_FRAME_MAX_STEPS,
        )
        .expect("run world model check");
        assert!(report.is_clean(), "{label}: {}", report.format_summary());
        assert_eq!(
            sim.flag("beacon_triggered"),
            expected_flag,
            "{label}: core beacon_triggered mismatch"
        );
        assert_eq!(
            oracle.bus().read_flag_at(0x7F_0010, 0),
            expected_flag,
            "{label}: oracle $7F0010 bit 0 mismatch"
        );
    }

    #[test]
    fn synthetic_world_model_check_beacon_activation_matches_core_probe_on_both_axes() {
        let right = InputFrame {
            move_x: 1,
            ..InputFrame::default()
        };
        let left = InputFrame {
            move_x: -1,
            ..InputFrame::default()
        };
        let up = InputFrame {
            move_y: -1,
            ..InputFrame::default()
        };
        let down = InputFrame {
            move_y: 1,
            ..InputFrame::default()
        };
        let confirm = InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        };

        // 1. Facing Right at valid position (712, 640) reaches beacon probe at (968, 640).
        let mut case1 = Vec::new();
        push_frames(&mut case1, 3, right);
        case1.push(confirm);
        assert_world_activation_case("facing_right_at_712_640", &case1, true);

        // 2. Facing Right at unrelated Y (880, 160) must NOT activate despite X overlap.
        let mut case2 = Vec::new();
        push_frames(&mut case2, 20, up);
        push_frames(&mut case2, 10, right);
        case2.push(confirm);
        assert_world_activation_case("facing_right_at_880_160_wrong_y", &case2, false);

        // 3. Facing Up from below beacon activates via Y probe.
        let mut case3 = Vec::new();
        push_frames(&mut case3, 15, down);
        push_frames(&mut case3, 21, right);
        push_frames(&mut case3, 1, up);
        case3.push(confirm);
        assert_world_activation_case("facing_up_from_below", &case3, true);

        // 4. Facing Down from above beacon activates via Y probe.
        let mut case4 = Vec::new();
        push_frames(&mut case4, 15, up);
        push_frames(&mut case4, 21, right);
        push_frames(&mut case4, 1, down);
        case4.push(confirm);
        assert_world_activation_case("facing_down_from_above", &case4, true);

        // 5. West wall confirm (x=88, probe_x wraps negative in 16-bit) must NOT activate,
        //    then walking around to right side facing Left activates via -X probe.
        let mut case5 = Vec::new();
        push_frames(&mut case5, 25, left);
        case5.push(confirm);
        push_frames(&mut case5, 15, up);
        push_frames(&mut case5, 59, right);
        push_frames(&mut case5, 15, down);
        push_frames(&mut case5, 1, left);
        case5.push(confirm);
        assert_world_activation_case("west_wall_wrap_and_facing_left", &case5, true);
    }

    #[test]
    fn boot_respects_small_instruction_cap_without_running_default_minimum() {
        // Endless loop without WAI: NOP; BRA -3
        let rom = build_minimal_4mb_hirom(&[0xEA, 0x80, 0xFD], &[0x40]);
        let mut oracle = SnesOracle::from_hirom_bytes(rom.clone());
        let executed = oracle.boot(12).expect("bounded boot succeeds");
        assert_eq!(executed, 12);
        assert!(!oracle.cpu().waiting_for_irq);

        let mut zero_cap = SnesOracle::from_hirom_bytes(rom);
        assert_eq!(zero_cap.boot(0).expect("zero boot cap"), 0);

        let mut world_small_cap = SnesOracle::from_hirom_bytes(build_world_model_test_rom());
        let stepped = world_small_cap.boot(3).expect("small world boot");
        assert_eq!(stepped, 3);
        assert!(!world_small_cap.cpu().waiting_for_irq);
    }

    #[test]
    fn step_frame_enforces_ntsc_cycle_budget_and_reports_instruction_cap_exhaustion() {
        // Boot into native 16-bit mode, enable NMI, then spin without WAI incrementing $7E0000:
        //   CLC; XCE; SEP #$20; LDA #$80; STA $4200; REP #$30; INC $00; BRA -4
        let reset_code: [u8; 13] = [
            0x18, 0xFB, // CLC; XCE
            0xE2, 0x20, // SEP #$20
            0xA9, 0x80, // LDA #$80
            0x8D, 0x00, 0x42, // STA $4200
            0xC2, 0x30, // REP #$30
            0xE6, 0x00, // INC $00
        ];
        // Extend with BRA -4 after reset_code in a mutable vec
        let mut reset = reset_code.to_vec();
        reset.extend_from_slice(&[0x80, 0xFC]); // BRA -4 -> loops INC $00 (6c) + BRA (3c) = 9 cycles/iter

        // NMI: PHP; SEP #$20; LDA $4212; STA $7E0302; LDA $4210; REP #$20; INC $0300; PLP; RTI
        let nmi: [u8; 18] = [
            0x08, // PHP
            0xE2, 0x20, // SEP #$20
            0xAD, 0x12, 0x42, // LDA $4212
            0x8F, 0x02, 0x03, 0x7E, // STA $7E0302 (records HVBJOY VBlank flag at NMI entry)
            0xAD, 0x10, 0x42, // LDA $4210 (acknowledge RDNMI)
            0xC2, 0x20, // REP #$20
            0xEE, 0x00, 0x03, // INC $0300 ($7E0300 frame counter)
        ];
        let mut nmi_full = nmi.to_vec();
        nmi_full.extend_from_slice(&[0x28, 0x40]); // PLP; RTI

        let rom = build_minimal_4mb_hirom(&reset, &nmi_full);
        let mut oracle = SnesOracle::from_hirom_bytes(rom);
        assert_eq!(oracle.boot(20).expect("boot 20"), 20);

        let cap_err = oracle
            .step_frame(0, 25)
            .expect_err("small instruction cap without WAI must error");
        assert!(matches!(
            cap_err,
            CpuError::InstructionLimitExceeded { limit: 25, .. }
        ));
        assert_eq!(
            oracle.bus_mut().read_u8(0x00_4212) & 0x80,
            0,
            "VBlank must be cleared even when frame hits instruction limit"
        );

        let before_main = oracle.bus().peek_u16(0x7E_0000);
        let before_nmi = oracle.bus().peek_u16(0x7E_0300);

        let frame1_clocks = oracle
            .step_frame(0, DEFAULT_FRAME_MAX_STEPS)
            .expect("frame 1 finishes NTSC master clock budget");
        assert!(frame1_clocks >= NTSC_FRAME_MASTER_CLOCKS);
        assert!(frame1_clocks < NTSC_FRAME_MASTER_CLOCKS + 256);
        assert_eq!(oracle.bus().peek_u8(0x7E_0302) & 0x80, 0x80);
        assert_eq!(oracle.bus_mut().read_u8(0x00_4212) & 0x80, 0);
        assert_eq!(oracle.bus().peek_u16(0x7E_0300), before_nmi + 1);
        let after_f1_main = oracle.bus().peek_u16(0x7E_0000);
        assert!(after_f1_main > before_main);

        let frame2_clocks = oracle
            .step_frame(0, DEFAULT_FRAME_MAX_STEPS)
            .expect("frame 2 finishes NTSC master clock budget");
        assert!(frame2_clocks >= NTSC_FRAME_MASTER_CLOCKS);
        assert!(frame2_clocks < NTSC_FRAME_MASTER_CLOCKS + 256);
        assert_eq!(oracle.bus().peek_u16(0x7E_0300), before_nmi + 2);
        let after_f2_main = oracle.bus().peek_u16(0x7E_0000);
        let slow_d1 = after_f1_main.wrapping_sub(before_main);
        let slow_d2 = after_f2_main.wrapping_sub(after_f1_main);
        assert!(
            slow_d1.abs_diff(slow_d2) <= 4,
            "main loop progress should match frame budget: d1={slow_d1}, d2={slow_d2}"
        );
        // SlowROM INC dp + BRA takes 76 master clocks (~4,699 iterations/frame, well below FastROM 5,956 assumption).
        assert!(
            slow_d1 <= 4_800,
            "SlowROM frame must respect SlowROM master clocks (got {slow_d1} iterations)"
        );

        // FastROM variant enabling $420D and branching to $80:8020 must execute more iterations in one NTSC frame.
        let fast_reset: [u8; 17] = [
            0x18, 0xFB, // CLC; XCE
            0xE2, 0x20, // SEP #$20
            0xA9, 0x01, // LDA #$01
            0x8D, 0x0D, 0x42, // STA $420D (enable FastROM for banks $80..$FF)
            0xA9, 0x80, // LDA #$80
            0x8D, 0x00, 0x42, // STA $4200
            0xC2, 0x30, // REP #$30
            0x5C, // JML opcode (address appended below)
        ];
        let mut fast_rom = build_minimal_4mb_hirom(&fast_reset, &nmi_full);
        fast_rom[0x8011..0x8014].copy_from_slice(&[0x20, 0x80, 0x80]); // JML $808020
        fast_rom[0x8020..0x8024].copy_from_slice(&[0xE6, 0x00, 0x80, 0xFC]); // INC $00; BRA -4
        let mut fast_oracle = SnesOracle::from_hirom_bytes(fast_rom);
        assert_eq!(fast_oracle.boot(20).expect("fast boot 20"), 20);
        let fast_before = fast_oracle.bus().peek_u16(0x7E_0000);
        let fast_clocks = fast_oracle
            .step_frame(0, DEFAULT_FRAME_MAX_STEPS)
            .expect("fast frame finishes NTSC master clock budget");
        assert!(fast_clocks >= NTSC_FRAME_MASTER_CLOCKS);
        let fast_iters = fast_oracle
            .bus()
            .peek_u16(0x7E_0000)
            .wrapping_sub(fast_before);
        assert!(
            fast_iters > slow_d1,
            "FastROM ({fast_iters} iters) should run more work per NTSC frame than SlowROM ({slow_d1} iters)"
        );
    }

    #[test]
    fn step_frame_advances_wai_idle_remainder_to_ntsc_frame_boundary() {
        let mut oracle = SnesOracle::from_hirom_bytes(build_world_model_test_rom());
        oracle.boot(DEFAULT_BOOT_MAX_STEPS).expect("boot");
        assert!(oracle.cpu().waiting_for_irq);

        let before_clocks = oracle.cpu().master_clocks;
        let before_cycles = oracle.cpu().cycles;

        for frame_idx in 0..3 {
            let clocks = oracle
                .step_frame(0, DEFAULT_FRAME_MAX_STEPS)
                .expect("wai frame step");
            assert_eq!(
                clocks, NTSC_FRAME_MASTER_CLOCKS,
                "frame {frame_idx} must advance full NTSC frame boundary across WAI idle"
            );
        }

        assert_eq!(
            oracle.cpu().master_clocks - before_clocks,
            3 * NTSC_FRAME_MASTER_CLOCKS
        );
        assert!(oracle.cpu().cycles > before_cycles);
    }

    #[test]
    fn synthetic_world_model_check_reads_unsigned_16bit_coordinates_at_and_above_0x8000() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mut db: pendulum_core::GameDatabase = pendulum_core::ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");

        db.maps.clear();
        db.maps.insert(
            "wide_room".to_string(),
            pendulum_schema::MapDef {
                id: "wide_room".to_string(),
                name: "Wide Room".to_string(),
                width: 136,
                height: 6,
                tile_size: 16,
                bottom_blank_rows: 0,
                kind: pendulum_schema::MapKind::Interior,
                era: None,
                mode7: None,
                wind_hazard: None,
                hdma: None,
                tileset: None,
                palette: None,
                music: None,
                script: None,
                tile_animations: Vec::new(),
                tile_copy: None,
                layers: Vec::new(),
                collision: vec![false; 136 * 6],
                spawns: vec![pendulum_schema::MapSpawn {
                    id: "default".to_string(),
                    tile_x: 128,
                    tile_y: 2,
                    facing: "down".to_string(),
                    anchor: pendulum_schema::SpawnAnchor::Center,
                }],
                exits: Vec::new(),
                actors: Vec::new(),
            },
        );
        db.scripts.clear();
        db.entry_map = "wide_room".to_string();
        db.entry_spawn = Some("default".to_string());

        let mut sim = pendulum_core::WorldSim::new(db).expect("boot wide world");
        assert_eq!(sim.player_pos_px(), (2056.0, 40.0));

        // Minimal WAI-idling HiROM with NMI ack + RTI.
        let mut rom = vec![0u8; pendulum_importer::HIROM_4MB_SIZE];
        rom[0x8000..0x8009]
            .copy_from_slice(&[0xA9, 0x80, 0x8D, 0x00, 0x42, 0xCB, 0x80, 0xFD, 0xEA]);
        rom[0x8400..0x8404].copy_from_slice(&[0xAD, 0x10, 0x42, 0x40]);
        rom[0xFFFC..0xFFFE].copy_from_slice(&0x8000u16.to_le_bytes());
        rom[0xFFEA..0xFFEC].copy_from_slice(&0x8400u16.to_le_bytes());
        rom[0xFFFA..0xFFFC].copy_from_slice(&0x8400u16.to_le_bytes());

        let mut oracle = SnesOracle::from_hirom_bytes(rom);
        oracle.boot(DEFAULT_BOOT_MAX_STEPS).expect("boot");
        oracle.bus_mut().write_u16(0x7E_0200, 0x8080); // 32,896 subpx = 2,056 px
        oracle.bus_mut().write_u16(0x7E_0202, 640); // 640 subpx = 40 px

        let mem_map = OracleMemoryMap {
            player_x_addr: 0x7E_0200,
            player_y_addr: 0x7E_0202,
            coord_subpx_scale: pendulum_core::sim::types::SUBPIXELS_PER_PIXEL,
            flags: Vec::new(),
        };

        let report = run_world_model_check(
            &mut oracle,
            &mut sim,
            &mem_map,
            &[InputFrame::default()],
            ModelCheckTolerance::default(),
            DEFAULT_FRAME_MAX_STEPS,
        )
        .expect("run wide model check");
        assert!(report.is_clean(), "{}", report.format_summary());
        assert_eq!(report.checks_passed, 1);
    }

    #[test]
    fn synthetic_campaign_model_self_test_passes_cleanly() {
        let summary = run_campaign_model_self_test().expect("campaign model self-test");
        assert!(
            summary.extended_battle_report.is_clean(),
            "{}",
            summary.extended_battle_report.format_summary()
        );
        assert_eq!(summary.extended_battle_report.frames_checked, 8);
        assert_eq!(summary.extended_battle_report.checks_passed, 8);
        assert!(
            summary.boss_phase_report.is_clean(),
            "{}",
            summary.boss_phase_report.format_summary()
        );
        assert_eq!(summary.boss_phase_report.frames_checked, 10);
        assert_eq!(summary.boss_phase_report.checks_passed, 10);
        assert!(
            summary.ending_resolution_report.is_clean(),
            "{}",
            summary.ending_resolution_report.format_summary()
        );
        assert_eq!(summary.ending_resolution_report.frames_checked, 8);
        assert_eq!(summary.ending_resolution_report.checks_passed, 8);
        assert!(
            summary.enemy_ai_report.is_clean(),
            "{}",
            summary.enemy_ai_report.format_summary()
        );
        assert_eq!(summary.enemy_ai_report.frames_checked, 8);
        assert_eq!(summary.enemy_ai_report.checks_passed, 8);
        assert!(
            summary.overworld_hazard_report.is_clean(),
            "{}",
            summary.overworld_hazard_report.format_summary()
        );
        assert_eq!(summary.overworld_hazard_report.frames_checked, 7);
        assert_eq!(summary.overworld_hazard_report.checks_passed, 7);
    }

    #[test]
    fn synthetic_boss_phase_model_check_detects_forced_divergence() {
        // World ROM does not write BOSS_LAYOUT.out_should_transition_addr (stays 0),
        // so an OnDefeat zero-HP case (core=true vs oracle=false) must surface as a mismatch.
        let mut broken = SnesOracle::from_hirom_bytes(build_world_model_test_rom());
        broken.boot(DEFAULT_BOOT_MAX_STEPS).expect("boot");
        let cases = vec![default_boss_phase_cases()[0].clone()];
        let report = run_boss_phase_model_check(&mut broken, &cases).expect("run model check");
        assert!(!report.is_clean());
        assert!(matches!(
            report.mismatches.as_slice(),
            [ModelCheckMismatch::BattleOutcome {
                case_label,
                oracle_kind: 0,
                core_kind: 1
            }] if case_label == "on_defeat_at_zero_hp"
        ));
    }

    #[test]
    fn synthetic_ending_resolution_model_check_detects_forced_divergence() {
        let mut broken = SnesOracle::from_hirom_bytes(build_world_model_test_rom());
        broken.boot(DEFAULT_BOOT_MAX_STEPS).expect("boot");
        let cases = vec![default_ending_resolution_cases()[0].clone()];
        let report =
            run_ending_resolution_model_check(&mut broken, &cases).expect("run ending model check");
        assert!(!report.is_clean());
        assert!(matches!(
            report.mismatches.as_slice(),
            [ModelCheckMismatch::BattleOutcome {
                case_label,
                oracle_kind: 0,
                core_kind: 4
            }] if case_label == "ending_fallback_clean_run"
        ));
    }

    #[test]
    fn synthetic_enemy_ai_model_check_detects_forced_divergence() {
        let mut broken = SnesOracle::from_hirom_bytes(build_world_model_test_rom());
        broken.boot(DEFAULT_BOOT_MAX_STEPS).expect("boot");
        let cases = vec![default_enemy_ai_model_cases()[2].clone()];
        let report = run_enemy_ai_model_check(&mut broken, &cases).expect("run ai model check");
        assert!(!report.is_clean());
        assert!(matches!(
            report.mismatches.as_slice(),
            [ModelCheckMismatch::BattleOutcome {
                case_label,
                oracle_kind: 0,
                core_kind: 1
            }] if case_label == "turn_hp_below_50_strict_fires"
        ));
    }

    #[test]
    fn synthetic_overworld_hazard_model_check_detects_forced_divergence() {
        let mut broken = SnesOracle::from_hirom_bytes(build_world_model_test_rom());
        broken.boot(DEFAULT_BOOT_MAX_STEPS).expect("boot");
        let cases = vec![default_overworld_hazard_cases()[0].clone()];
        let report = run_overworld_hazard_model_check(&mut broken, &cases)
            .expect("run overworld model check");
        assert!(!report.is_clean());
        assert!(matches!(
            report.mismatches.as_slice(),
            [ModelCheckMismatch::PlayerPosition { .. }]
        ));
    }
}
