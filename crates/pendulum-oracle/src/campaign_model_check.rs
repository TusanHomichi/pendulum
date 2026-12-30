use std::collections::BTreeMap;
use std::path::Path;

use pendulum_core::sim::types::SUBPIXELS_PER_PIXEL;
use pendulum_core::{
    BattleMode, BattlePhase, BattleState, ContentStack, Direction, InputFrame, PartyVitals,
};
use pendulum_schema::{
    CharacterStats, Element, ElementAffinity, EnemyDef, EnemyPhaseTransition, EnemyPhaseTrigger,
    MultipartRole,
};

use crate::campaign_systems_model_check::{
    build_ending_model_test_rom, build_enemy_ai_model_test_rom, default_ending_resolution_cases,
    default_enemy_ai_model_cases, run_ending_resolution_model_check, run_enemy_ai_model_check,
};
use crate::cpu::CpuError;
use crate::model_check::{
    BattleMathCase, DEFAULT_BOOT_MAX_STEPS, DEFAULT_FRAME_MAX_STEPS, ModelCheckMismatch,
    ModelCheckReport, ModelCheckTolerance, SnesOracle, run_battle_math_model_check,
};
use crate::overworld_hazard_model_check::{
    build_overworld_hazard_model_test_rom, default_overworld_hazard_cases,
    run_overworld_hazard_model_check,
};
use crate::synth::{Asm65816, battle_math_memory_map, build_battle_math_test_rom, build_hirom_4mb};

const BOSS_CODE_ORG: u16 = 0x8000;
const BOSS_NMI_ORG: u16 = 0x8400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BossPhaseMemoryMap {
    pub boss_hp_addr: u32,
    pub boss_max_hp_addr: u32,
    pub trigger_kind_addr: u32,
    pub param_addr: u32,
    pub ai_turns_taken_addr: u32,
    pub parts_total_addr: u32,
    pub parts_alive_addr: u32,
    pub trigger_flag_addr: u32,
    pub out_should_transition_addr: u32,
}

const BOSS_LAYOUT: BossPhaseMemoryMap = BossPhaseMemoryMap {
    boss_hp_addr: 0x7E_1200,
    boss_max_hp_addr: 0x7E_1202,
    param_addr: 0x7E_1204,
    ai_turns_taken_addr: 0x7E_1206,
    trigger_kind_addr: 0x7E_1208,
    parts_total_addr: 0x7E_1209,
    parts_alive_addr: 0x7E_120A,
    trigger_flag_addr: 0x7E_120B,
    out_should_transition_addr: 0x7E_120C,
};

/// Deterministic mid-battle boss phase transition 65C816 model-check case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BossPhaseCase {
    pub label: String,
    pub trigger: EnemyPhaseTrigger,
    pub boss_hp: u16,
    pub boss_max_hp: u16,
    pub ai_turns_taken: u16,
    pub parts_total: u8,
    pub parts_alive: u8,
}

/// Summary returned by [`run_campaign_model_self_test`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CampaignModelCheckSummary {
    pub extended_battle_report: ModelCheckReport,
    pub boss_phase_report: ModelCheckReport,
    pub ending_resolution_report: ModelCheckReport,
    pub enemy_ai_report: ModelCheckReport,
    pub overworld_hazard_report: ModelCheckReport,
}

impl CampaignModelCheckSummary {
    pub fn is_clean(&self) -> bool {
        self.extended_battle_report.is_clean()
            && self.boss_phase_report.is_clean()
            && self.ending_resolution_report.is_clean()
            && self.enemy_ai_report.is_clean()
            && self.overworld_hazard_report.is_clean()
    }
}

/// Returns 8 edge-case combat-math scenarios beyond `default_battle_math_cases`.
pub fn extended_battle_math_cases() -> Vec<BattleMathCase> {
    vec![
        BattleMathCase {
            label: "zero_defense_physical".to_string(),
            attacker_power: 32,
            target_defense: 0,
            element: Element::Physical,
            affinity: ElementAffinity::Normal,
            protect: false,
            barrier: false,
            core_protected: false,
        },
        BattleMathCase {
            label: "underflow_clamped_to_one".to_string(),
            attacker_power: 4,
            target_defense: 80,
            element: Element::Physical,
            affinity: ElementAffinity::Normal,
            protect: false,
            barrier: false,
            core_protected: false,
        },
        BattleMathCase {
            label: "late_game_high_power_fire_weak".to_string(),
            attacker_power: 220,
            target_defense: 45,
            element: Element::Fire,
            affinity: ElementAffinity::Weak,
            protect: false,
            barrier: false,
            core_protected: false,
        },
        BattleMathCase {
            label: "shadow_absorb_with_barrier".to_string(),
            attacker_power: 40,
            target_defense: 15,
            element: Element::Shadow,
            affinity: ElementAffinity::Absorb,
            protect: false,
            barrier: true,
            core_protected: false,
        },
        BattleMathCase {
            label: "water_immune_with_protect".to_string(),
            attacker_power: 35,
            target_defense: 12,
            element: Element::Water,
            affinity: ElementAffinity::Immune,
            protect: true,
            barrier: false,
            core_protected: false,
        },
        BattleMathCase {
            label: "lightning_resist_and_barrier".to_string(),
            attacker_power: 30,
            target_defense: 10,
            element: Element::Lightning,
            affinity: ElementAffinity::Resist,
            protect: false,
            barrier: true,
            core_protected: false,
        },
        BattleMathCase {
            label: "physical_protect_and_core_shield".to_string(),
            attacker_power: 64,
            target_defense: 16,
            element: Element::Physical,
            affinity: ElementAffinity::Normal,
            protect: true,
            barrier: false,
            core_protected: true,
        },
        BattleMathCase {
            label: "fire_weak_with_barrier".to_string(),
            attacker_power: 50,
            target_defense: 20,
            element: Element::Fire,
            affinity: ElementAffinity::Weak,
            protect: false,
            barrier: true,
            core_protected: false,
        },
    ]
}

/// Builds a clean-room 4 MiB synthetic HiROM implementing mid-battle boss phase trigger evaluation on 65C816.
pub fn build_boss_phase_model_test_rom() -> Vec<u8> {
    let mut boot = Asm65816::new(BOSS_CODE_ORG);
    boot.op(0x18); // CLC
    boot.op(0xFB); // XCE -> native
    boot.op_u8(0xE2, 0x20); // SEP #$20
    boot.op_u8(0xA9, 0x80); // enable NMI
    boot.op_u16(0x8D, 0x4200);
    boot.op_u8(0xC2, 0x30); // REP #$30
    boot.label("loop");
    boot.op(0xCB); // WAI
    boot.jmp_abs_label("loop");
    let boot_bytes = boot.finish();

    let mut nmi = Asm65816::new(BOSS_NMI_ORG);
    nmi.op_u8(0xE2, 0x20); // SEP #$20 -> 8-bit A
    nmi.op_u24(0xAF, BOSS_LAYOUT.trigger_flag_addr);
    nmi.branch(0xD0, "run_eval");
    nmi.jmp_abs_label("nmi_end");

    nmi.label("run_eval");
    nmi.op_u8(0xA9, 0);
    nmi.op_u24(0x8F, BOSS_LAYOUT.trigger_flag_addr);

    nmi.op_u24(0xAF, BOSS_LAYOUT.trigger_kind_addr);
    nmi.branch(0xF0, "kind_on_defeat");
    nmi.op_u8(0xC9, 1);
    nmi.branch(0xF0, "kind_hp_pct");
    nmi.op_u8(0xC9, 2);
    nmi.branch(0xF0, "kind_after_turns");
    nmi.op_u8(0xC9, 3);
    nmi.branch(0xF0, "kind_parts_dead");
    nmi.jmp_abs_label("ret_zero");

    // 0: OnDefeat (boss_hp == 0)
    nmi.label("kind_on_defeat");
    nmi.op_u8(0xC2, 0x20); // 16-bit A
    nmi.op_u24(0xAF, BOSS_LAYOUT.boss_hp_addr);
    nmi.branch(0xF0, "on_defeat_yes");
    nmi.jmp_abs_label("ret_zero_8");
    nmi.label("on_defeat_yes");
    nmi.jmp_abs_label("ret_one_8");

    // 1: HpAtOrBelowPct (boss_hp > 0 && boss_hp * 100 <= boss_max_hp * param)
    nmi.label("kind_hp_pct");
    nmi.op_u8(0xC2, 0x20); // 16-bit A
    nmi.op_u24(0xAF, BOSS_LAYOUT.boss_hp_addr);
    nmi.branch(0xD0, "hp_pct_alive");
    nmi.jmp_abs_label("ret_zero_8");
    nmi.label("hp_pct_alive");
    nmi.op_u8(0x85, 0x1C);
    nmi.op_u8(0xE2, 0x20); // 8-bit A
    nmi.op_u8(0xA9, 100);
    nmi.op_u8(0x85, 0x1E);
    nmi.jsr_abs_label("mul_16_by_8");
    nmi.op_u8(0xA5, 0x20);
    nmi.op_u8(0x85, 0x24);
    nmi.op_u8(0xA5, 0x22);
    nmi.op_u8(0x85, 0x26);
    nmi.op_u24(0xAF, BOSS_LAYOUT.boss_max_hp_addr);
    nmi.op_u8(0x85, 0x1C);
    nmi.op_u8(0xE2, 0x20); // 8-bit A
    nmi.op_u24(0xAF, BOSS_LAYOUT.param_addr);
    nmi.op_u8(0x85, 0x1E);
    nmi.jsr_abs_label("mul_16_by_8");
    nmi.op(0x38); // SEC
    nmi.op_u8(0xA5, 0x20);
    nmi.op_u8(0xE5, 0x24);
    nmi.op_u8(0xA5, 0x22);
    nmi.op_u8(0xE5, 0x26);
    nmi.branch(0xB0, "hp_pct_yes");
    nmi.jmp_abs_label("ret_zero_8");
    nmi.label("hp_pct_yes");
    nmi.jmp_abs_label("ret_one_8");

    // 2: AfterTurns (boss_hp > 0 && ai_turns_taken >= param)
    nmi.label("kind_after_turns");
    nmi.op_u8(0xC2, 0x20); // 16-bit A
    nmi.op_u24(0xAF, BOSS_LAYOUT.boss_hp_addr);
    nmi.branch(0xD0, "after_turns_alive");
    nmi.jmp_abs_label("ret_zero_8");
    nmi.label("after_turns_alive");
    nmi.op_u24(0xAF, BOSS_LAYOUT.param_addr);
    nmi.op_u8(0x85, 0x1E);
    nmi.op_u24(0xAF, BOSS_LAYOUT.ai_turns_taken_addr);
    nmi.op_u8(0xC5, 0x1E);
    nmi.branch(0xB0, "after_turns_yes");
    nmi.jmp_abs_label("ret_zero_8");
    nmi.label("after_turns_yes");
    nmi.jmp_abs_label("ret_one_8");

    // 3: MultipartPartsDead (boss_hp > 0 && parts_total > 0 && parts_alive == 0)
    nmi.label("kind_parts_dead");
    nmi.op_u8(0xC2, 0x20); // 16-bit A
    nmi.op_u24(0xAF, BOSS_LAYOUT.boss_hp_addr);
    nmi.branch(0xD0, "parts_boss_alive");
    nmi.jmp_abs_label("ret_zero_8");
    nmi.label("parts_boss_alive");
    nmi.op_u8(0xE2, 0x20); // 8-bit A
    nmi.op_u24(0xAF, BOSS_LAYOUT.parts_total_addr);
    nmi.branch(0xD0, "parts_exist");
    nmi.jmp_abs_label("ret_zero");
    nmi.label("parts_exist");
    nmi.op_u24(0xAF, BOSS_LAYOUT.parts_alive_addr);
    nmi.branch(0xF0, "parts_all_dead");
    nmi.jmp_abs_label("ret_zero");
    nmi.label("parts_all_dead");
    nmi.jmp_abs_label("ret_one");

    nmi.label("ret_zero_8");
    nmi.op_u8(0xE2, 0x20);
    nmi.label("ret_zero");
    nmi.op_u8(0xA9, 0);
    nmi.op_u24(0x8F, BOSS_LAYOUT.out_should_transition_addr);
    nmi.jmp_abs_label("nmi_end");

    nmi.label("ret_one_8");
    nmi.op_u8(0xE2, 0x20);
    nmi.label("ret_one");
    nmi.op_u8(0xA9, 1);
    nmi.op_u24(0x8F, BOSS_LAYOUT.out_should_transition_addr);

    nmi.label("nmi_end");
    nmi.op_u16(0xAD, 0x4210);
    nmi.op(0x40);

    // Multiply 16-bit DP $1C by 8-bit DP $1E -> 32-bit result in DP $22:$20 (returns in 16-bit A).
    nmi.label("mul_16_by_8");
    nmi.op_u8(0xA5, 0x1C);
    nmi.op_u16(0x8D, 0x4202);
    nmi.op_u8(0xA5, 0x1E);
    nmi.op_u16(0x8D, 0x4203);
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u16(0xAD, 0x4216);
    nmi.op_u8(0x85, 0x20);
    nmi.op_u8(0xE2, 0x20);
    nmi.op_u8(0xA5, 0x1D);
    nmi.op_u16(0x8D, 0x4202);
    nmi.op_u8(0xA5, 0x1E);
    nmi.op_u16(0x8D, 0x4203);
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u16(0xAD, 0x4216);
    nmi.op(0xEB);
    nmi.op_u8(0x85, 0x22);
    nmi.op_u16(0x29, 0xFF00);
    nmi.op(0x18);
    nmi.op_u8(0x65, 0x20);
    nmi.op_u8(0x85, 0x20);
    nmi.op_u8(0xA5, 0x22);
    nmi.op_u16(0x29, 0x00FF);
    nmi.op_u16(0x69, 0x0000);
    nmi.op_u8(0x85, 0x22);
    nmi.op(0x60);

    let nmi_bytes = nmi.finish();
    build_hirom_4mb(
        "PENDULUM BOSS MODEL",
        &[(BOSS_CODE_ORG, &boot_bytes), (BOSS_NMI_ORG, &nmi_bytes)],
        BOSS_CODE_ORG,
        BOSS_NMI_ORG,
    )
}

/// Returns 10 canonical boss phase transition boundary cases.
pub fn default_boss_phase_cases() -> Vec<BossPhaseCase> {
    vec![
        BossPhaseCase {
            label: "on_defeat_at_zero_hp".to_string(),
            trigger: EnemyPhaseTrigger::OnDefeat,
            boss_hp: 0,
            boss_max_hp: 240,
            ai_turns_taken: 0,
            parts_total: 0,
            parts_alive: 0,
        },
        BossPhaseCase {
            label: "on_defeat_at_one_hp".to_string(),
            trigger: EnemyPhaseTrigger::OnDefeat,
            boss_hp: 1,
            boss_max_hp: 240,
            ai_turns_taken: 0,
            parts_total: 0,
            parts_alive: 0,
        },
        BossPhaseCase {
            label: "hp_pct_50_exact_boundary".to_string(),
            trigger: EnemyPhaseTrigger::HpAtOrBelowPct { pct: 50 },
            boss_hp: 120,
            boss_max_hp: 240,
            ai_turns_taken: 0,
            parts_total: 0,
            parts_alive: 0,
        },
        BossPhaseCase {
            label: "hp_pct_50_one_above".to_string(),
            trigger: EnemyPhaseTrigger::HpAtOrBelowPct { pct: 50 },
            boss_hp: 121,
            boss_max_hp: 240,
            ai_turns_taken: 0,
            parts_total: 0,
            parts_alive: 0,
        },
        BossPhaseCase {
            label: "hp_pct_50_dead_boss".to_string(),
            trigger: EnemyPhaseTrigger::HpAtOrBelowPct { pct: 50 },
            boss_hp: 0,
            boss_max_hp: 240,
            ai_turns_taken: 0,
            parts_total: 0,
            parts_alive: 0,
        },
        BossPhaseCase {
            label: "after_turns_3_at_turn_2".to_string(),
            trigger: EnemyPhaseTrigger::AfterTurns { turns: 3 },
            boss_hp: 300,
            boss_max_hp: 300,
            ai_turns_taken: 2,
            parts_total: 0,
            parts_alive: 0,
        },
        BossPhaseCase {
            label: "after_turns_3_at_turn_3".to_string(),
            trigger: EnemyPhaseTrigger::AfterTurns { turns: 3 },
            boss_hp: 300,
            boss_max_hp: 300,
            ai_turns_taken: 3,
            parts_total: 0,
            parts_alive: 0,
        },
        BossPhaseCase {
            label: "parts_dead_one_part_still_alive".to_string(),
            trigger: EnemyPhaseTrigger::MultipartPartsDead,
            boss_hp: 400,
            boss_max_hp: 400,
            ai_turns_taken: 0,
            parts_total: 2,
            parts_alive: 1,
        },
        BossPhaseCase {
            label: "parts_dead_all_parts_destroyed".to_string(),
            trigger: EnemyPhaseTrigger::MultipartPartsDead,
            boss_hp: 400,
            boss_max_hp: 400,
            ai_turns_taken: 0,
            parts_total: 2,
            parts_alive: 0,
        },
        BossPhaseCase {
            label: "parts_dead_without_parts".to_string(),
            trigger: EnemyPhaseTrigger::MultipartPartsDead,
            boss_hp: 400,
            boss_max_hp: 400,
            ai_turns_taken: 0,
            parts_total: 0,
            parts_alive: 0,
        },
    ]
}

fn evaluate_core_boss_phase_case(
    base_db: &pendulum_core::GameDatabase,
    case: &BossPhaseCase,
) -> bool {
    let mut db = base_db.clone();
    let mut boss = EnemyDef {
        name: "Model Boss".to_string(),
        sprite: "monument".to_string(),
        level: 5,
        stats: CharacterStats {
            hp: u32::from(case.boss_max_hp.max(1)),
            mp: 0,
            power: 8,
            speed: 5,
            magic: 5,
            defense: 5,
            magic_defense: 5,
        },
        stamina: 0,
        hit: 0,
        evade: 0,
        exp: 10,
        gold: 10,
        tech_points: 1,
        drop_item: None,
        charm_item: None,
        elemental_affinities: BTreeMap::new(),
        status_immunities: Vec::new(),
        ai_script: None,
        multipart_group: Some("model_grp".to_string()),
        multipart_role: if matches!(case.trigger, EnemyPhaseTrigger::MultipartPartsDead) {
            MultipartRole::Core
        } else {
            MultipartRole::Standard
        },
        protected_while_parts_alive: false,
        phase_transitions: vec![EnemyPhaseTransition {
            trigger: case.trigger.clone(),
            next_enemy_id: "enemy.model_boss_next".to_string(),
            banner: "Phase Shift!".to_string(),
            spawn_enemies: Vec::new(),
            music: None,
            hdma_effect: None,
            heal_to_full: false,
            clear_statuses: true,
            shake_intensity_px: 0,
        }],
        can_flee: false,
    };
    let next_boss = EnemyDef {
        name: "Model Boss P2".to_string(),
        phase_transitions: Vec::new(),
        ..boss.clone()
    };
    let part_def = EnemyDef {
        name: "Model Part".to_string(),
        multipart_group: Some("model_grp".to_string()),
        multipart_role: MultipartRole::Part,
        phase_transitions: Vec::new(),
        ..boss.clone()
    };
    if !matches!(case.trigger, EnemyPhaseTrigger::MultipartPartsDead) {
        boss.multipart_group = None;
    }

    db.enemies.insert("enemy.model_boss".to_string(), boss);
    db.enemies
        .insert("enemy.model_boss_next".to_string(), next_boss);
    db.enemies.insert("enemy.model_part".to_string(), part_def);

    let mut vitals = BTreeMap::new();
    let hero_def = &db.characters["hero.traveler"];
    vitals.insert(
        "hero.traveler".to_string(),
        PartyVitals {
            level: 1,
            hp: hero_def.base_stats.hp,
            max_hp: hero_def.base_stats.hp,
            mp: hero_def.base_stats.mp,
            max_mp: hero_def.base_stats.mp,
            exp: 0,
            tech_points: 0,
        },
    );
    let mut enemies = vec!["enemy.model_boss".to_string()];
    enemies.extend(vec![
        "enemy.model_part".to_string();
        usize::from(case.parts_total)
    ]);

    let mut battle = BattleState::start(
        "boss_phase_model",
        &enemies,
        BattleMode::Wait,
        &["hero.traveler".to_string()],
        &vitals,
        &BTreeMap::new(),
        &[(100 * SUBPIXELS_PER_PIXEL, 100 * SUBPIXELS_PER_PIXEL)],
        Direction::Right,
        db.maps.values().next().expect("sandbox map"),
        &db,
    )
    .expect("start phase model battle");

    battle.phase = BattlePhase::Active;
    for member in &mut battle.party {
        member.atb = 0;
    }
    for enemy in &mut battle.enemies {
        enemy.atb = 0;
    }
    battle.enemies[0].hp = u32::from(case.boss_hp);
    battle.enemies[0].ai_turns_taken = case.ai_turns_taken;
    for idx in 0..usize::from(case.parts_total) {
        if idx >= usize::from(case.parts_alive) {
            battle.enemies[1 + idx].hp = 0;
        }
    }

    let mut inv = BTreeMap::new();
    let mut sfx = Vec::new();
    let _ = battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
    matches!(battle.phase, BattlePhase::PhaseTransition { .. })
}

/// Evaluates mid-battle boss phase triggers on both the synthetic 65C816 model and `pendulum-core`.
pub fn run_boss_phase_model_check(
    oracle: &mut SnesOracle,
    cases: &[BossPhaseCase],
) -> Result<ModelCheckReport, CpuError> {
    let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("packs/sandbox");
    let base_db = ContentStack::mount([&pack])
        .expect("mount sandbox")
        .load_database()
        .expect("load sandbox");

    let mut report = ModelCheckReport {
        frames_checked: 0,
        checks_passed: 0,
        mismatches: Vec::new(),
    };

    for case in cases {
        let (trigger_kind, param) = match case.trigger {
            EnemyPhaseTrigger::OnDefeat => (0u8, 0u16),
            EnemyPhaseTrigger::HpAtOrBelowPct { pct } => (1u8, u16::from(pct)),
            EnemyPhaseTrigger::AfterTurns { turns } => (2u8, turns),
            EnemyPhaseTrigger::MultipartPartsDead => (3u8, 0u16),
        };
        oracle
            .bus_mut()
            .write_u16(BOSS_LAYOUT.boss_hp_addr, case.boss_hp);
        oracle
            .bus_mut()
            .write_u16(BOSS_LAYOUT.boss_max_hp_addr, case.boss_max_hp);
        oracle
            .bus_mut()
            .write_u8(BOSS_LAYOUT.trigger_kind_addr, trigger_kind);
        oracle.bus_mut().write_u16(BOSS_LAYOUT.param_addr, param);
        oracle
            .bus_mut()
            .write_u16(BOSS_LAYOUT.ai_turns_taken_addr, case.ai_turns_taken);
        oracle
            .bus_mut()
            .write_u8(BOSS_LAYOUT.parts_total_addr, case.parts_total);
        oracle
            .bus_mut()
            .write_u8(BOSS_LAYOUT.parts_alive_addr, case.parts_alive);
        oracle.bus_mut().write_u8(BOSS_LAYOUT.trigger_flag_addr, 1);

        oracle.step_frame(0, DEFAULT_FRAME_MAX_STEPS)?;
        let oracle_should = oracle.bus().peek_u8(BOSS_LAYOUT.out_should_transition_addr) != 0;
        let core_should = evaluate_core_boss_phase_case(&base_db, case);

        if oracle_should == core_should {
            report.checks_passed += 1;
        } else {
            report.mismatches.push(ModelCheckMismatch::BattleOutcome {
                case_label: case.label.clone(),
                oracle_kind: u8::from(oracle_should),
                core_kind: u8::from(core_should),
            });
        }
        report.frames_checked += 1;
    }

    Ok(report)
}

/// Runs the expanded synthetic 65C816 campaign model-check suites (extended combat math, boss phases,
/// endings, enemy AI, and overworld hazards).
pub fn run_campaign_model_self_test() -> Result<CampaignModelCheckSummary, CpuError> {
    let mut battle_oracle = SnesOracle::from_hirom_bytes(build_battle_math_test_rom());
    battle_oracle.boot(DEFAULT_BOOT_MAX_STEPS)?;
    let extended_battle_report = run_battle_math_model_check(
        &mut battle_oracle,
        &extended_battle_math_cases(),
        &battle_math_memory_map(),
        ModelCheckTolerance::default(),
        DEFAULT_FRAME_MAX_STEPS,
    )?;

    let mut phase_oracle = SnesOracle::from_hirom_bytes(build_boss_phase_model_test_rom());
    phase_oracle.boot(DEFAULT_BOOT_MAX_STEPS)?;
    let boss_phase_report =
        run_boss_phase_model_check(&mut phase_oracle, &default_boss_phase_cases())?;

    let mut ending_oracle = SnesOracle::from_hirom_bytes(build_ending_model_test_rom());
    ending_oracle.boot(DEFAULT_BOOT_MAX_STEPS)?;
    let ending_resolution_report =
        run_ending_resolution_model_check(&mut ending_oracle, &default_ending_resolution_cases())?;

    let mut ai_oracle = SnesOracle::from_hirom_bytes(build_enemy_ai_model_test_rom());
    ai_oracle.boot(DEFAULT_BOOT_MAX_STEPS)?;
    let enemy_ai_report =
        run_enemy_ai_model_check(&mut ai_oracle, &default_enemy_ai_model_cases())?;

    let mut ow_oracle = SnesOracle::from_hirom_bytes(build_overworld_hazard_model_test_rom());
    ow_oracle.boot(DEFAULT_BOOT_MAX_STEPS)?;
    let overworld_hazard_report =
        run_overworld_hazard_model_check(&mut ow_oracle, &default_overworld_hazard_cases())?;

    Ok(CampaignModelCheckSummary {
        extended_battle_report,
        boss_phase_report,
        ending_resolution_report,
        enemy_ai_report,
        overworld_hazard_report,
    })
}
