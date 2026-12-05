pub mod bus;
pub mod cpu;
pub mod memory_map;
pub mod parity;
pub mod synth;

pub use bus::{
    JOY_A, JOY_B, JOY_DOWN, JOY_L, JOY_LEFT, JOY_R, JOY_RIGHT, JOY_SELECT, JOY_START, JOY_UP,
    JOY_X, JOY_Y, SRAM_SIZE, STORY_FLAGS_BASE, SnesBus, WRAM_SIZE,
};
pub use cpu::{Cpu65816, CpuError};
pub use memory_map::{
    BattleMathMemoryMap, FlagBinding, OracleMemoryMap, input_frame_to_snes_joypad,
};
pub use parity::{
    BattleMathCase, DEFAULT_FRAME_MAX_STEPS, ParityMismatch, ParityReport, ParityTolerance,
    SnesOracle, run_battle_math_parity, run_world_parity,
};
pub use synth::{
    battle_math_memory_map, build_battle_math_test_rom, build_parity_world_sim,
    build_world_parity_test_rom, default_battle_math_cases, default_world_parity_inputs,
    run_builtin_self_test,
};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use pendulum_core::InputFrame;

    use super::*;

    #[test]
    fn world_parity_passes_lockstep_against_pendulum_core() {
        let (world_report, _) = run_builtin_self_test().expect("self-test");
        assert!(world_report.is_clean(), "{}", world_report.format_summary());
        assert_eq!(world_report.frames_checked, 120);
        assert_eq!(world_report.checks_passed, 240);
    }

    #[test]
    fn battle_math_parity_passes_all_elements_affinities_and_mitigations() {
        let (_, battle_report) = run_builtin_self_test().expect("self-test");
        assert!(
            battle_report.is_clean(),
            "{}",
            battle_report.format_summary()
        );
        assert_eq!(battle_report.frames_checked, 8);
        assert_eq!(battle_report.checks_passed, 8);
    }

    #[test]
    fn parity_harness_detects_flag_position_and_damage_divergences() {
        let mut world_oracle = SnesOracle::from_hirom_bytes(build_world_parity_test_rom());
        world_oracle.boot(DEFAULT_FRAME_MAX_STEPS).expect("boot");
        let (mut world_sim, mem_map) = build_parity_world_sim();

        // Corrupt oracle player_x WRAM and flip flag mismatch before comparing one idle frame.
        world_oracle.bus_mut().write_u16(0x7E_0200, 999);
        world_oracle.bus_mut().write_u8(0x7F_0010, 0x01);
        let div_world = run_world_parity(
            &mut world_oracle,
            &mut world_sim,
            &mem_map,
            &[InputFrame::default()],
            ParityTolerance::default(),
            DEFAULT_FRAME_MAX_STEPS,
        )
        .expect("run");
        assert!(!div_world.is_clean());
        assert!(
            div_world
                .mismatches
                .iter()
                .any(|m| matches!(m, ParityMismatch::PlayerPosition { .. }))
        );
        assert!(
            div_world
                .mismatches
                .iter()
                .any(|m| matches!(m, ParityMismatch::StoryFlag { .. }))
        );

        // Corrupt battle math case against an oracle whose defense disagrees.
        let mut battle_oracle = SnesOracle::from_hirom_bytes(build_battle_math_test_rom());
        battle_oracle.boot(DEFAULT_FRAME_MAX_STEPS).expect("boot");
        // Write a battle ROM where no NMI computes (force 0 outcome/amount) so BattleDamage/Outcome mismatch fires.
        let mut broken = SnesOracle::from_hirom_bytes(build_world_parity_test_rom());
        broken.boot(DEFAULT_FRAME_MAX_STEPS).expect("boot");
        let bad_cases = vec![default_battle_math_cases()[5].clone()]; // fire_immune => core wants kind 1 (Immune), broken outputs 0
        let div_outcome = run_battle_math_parity(
            &mut broken,
            &bad_cases,
            &battle_math_memory_map(),
            ParityTolerance::default(),
            DEFAULT_FRAME_MAX_STEPS,
        )
        .expect("run");
        assert!(
            div_outcome
                .mismatches
                .iter()
                .any(|m| matches!(m, ParityMismatch::BattleOutcome { .. }))
        );

        let wrong_dmg_cases = vec![default_battle_math_cases()[0].clone()]; // physical_normal => kind 0, amount 42; broken outputs 0
        let div_damage = run_battle_math_parity(
            &mut broken,
            &wrong_dmg_cases,
            &battle_math_memory_map(),
            ParityTolerance::default(),
            DEFAULT_FRAME_MAX_STEPS,
        )
        .expect("run");
        assert!(
            div_damage
                .mismatches
                .iter()
                .any(|m| matches!(m, ParityMismatch::BattleDamage { .. }))
        );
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
}
