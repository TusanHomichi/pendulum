use std::collections::BTreeMap;
use std::path::Path;

use pendulum_core::battle::BattleMenuFocus;
use pendulum_core::sim::types::SUBPIXELS_PER_PIXEL;
use pendulum_core::{
    BattleMode, BattlePhase, BattleState, ContentStack, Direction, GameDatabase, InputFrame,
    PartyVitals, PendingPartyAction, WorldSim,
};
use pendulum_schema::{
    AoeGeometry, CharacterStats, Element, EndingDef, EnemyAiAction, EnemyAiCondition, EnemyAiDef,
    EnemyAiRule, EnemyDef, EnemyTargetPolicy, FlagDef, MultipartRole, StatusEffect, TechDef,
    TechKind,
};

use crate::cpu::CpuError;
use crate::model_check::{
    DEFAULT_FRAME_MAX_STEPS, ModelCheckMismatch, ModelCheckReport, SnesOracle,
};
use crate::synth::{Asm65816, build_hirom_4mb};

pub(crate) const CODE_ORG: u16 = 0x8000;
pub(crate) const NMI_ORG: u16 = 0x8400;

// Suite A WRAM ($7E1300..$7E1305)
const END_FLAG_MASK_ADDR: u32 = 0x7E_1300;
const END_HAS_COMPANION_ADDR: u32 = 0x7E_1301;
const END_CLEAR_COUNT_ADDR: u32 = 0x7E_1302;
const END_TRIGGER_ADDR: u32 = 0x7E_1303;
const END_OUT_CODE_ADDR: u32 = 0x7E_1304;

// Suite B WRAM ($7E1400..$7E140C)
const AI_IS_COUNTER_ADDR: u32 = 0x7E_1400;
const AI_HIT_ELEM_ADDR: u32 = 0x7E_1401;
const AI_HP_ADDR: u32 = 0x7E_1402;
const AI_MAX_HP_ADDR: u32 = 0x7E_1404;
const AI_TURNS_ADDR: u32 = 0x7E_1406;
const AI_RULE0_CD_ADDR: u32 = 0x7E_1408;
const AI_COUNTER0_CD_ADDR: u32 = 0x7E_1409;
const AI_TRIGGER_ADDR: u32 = 0x7E_140A;
const AI_OUT_CODE_ADDR: u32 = 0x7E_140B;

/// Branching ending resolution 65C816 model-check case compared across synthetic WRAM and `WorldSim::resolve_ending`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndingResolutionCase {
    pub label: String,
    pub flag_a: bool,
    pub flag_b: bool,
    pub flag_c: bool,
    pub has_companion: bool,
    pub clear_count: u8,
}

/// Enemy AI turn/counter rule 65C816 model-check case compared across synthetic WRAM and `BattleState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnemyAiModelCase {
    pub label: String,
    pub is_counter: bool,
    pub hit_element: Element,
    pub hp: u16,
    pub max_hp: u16,
    pub ai_turns_taken: u16,
    pub rule0_cooldown: u16,
    pub counter0_cooldown: u16,
}

pub(crate) fn load_sandbox_db() -> GameDatabase {
    let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("packs/sandbox");
    ContentStack::mount([&pack])
        .expect("mount sandbox")
        .load_database()
        .expect("load sandbox")
}

pub(crate) fn build_wai_boot() -> Vec<u8> {
    let mut boot = Asm65816::new(CODE_ORG);
    boot.op(0x18); // CLC
    boot.op(0xFB); // XCE -> native
    boot.op_u8(0xE2, 0x20); // SEP #$20
    boot.op_u8(0xA9, 0x80); // enable NMI
    boot.op_u16(0x8D, 0x4200);
    boot.op_u8(0xC2, 0x30); // REP #$30
    boot.label("loop");
    boot.op(0xCB); // WAI
    boot.jmp_abs_label("loop");
    boot.finish()
}

/// Builds a clean-room 4 MiB synthetic HiROM evaluating branching campaign endings on 65C816.
pub fn build_ending_model_test_rom() -> Vec<u8> {
    let boot_bytes = build_wai_boot();
    let mut nmi = Asm65816::new(NMI_ORG);

    nmi.op_u8(0xE2, 0x20); // SEP #$20 -> 8-bit A
    nmi.op_u24(0xAF, END_TRIGGER_ADDR);
    nmi.branch(0xD0, "run_eval");
    nmi.jmp_abs_label("nmi_end");

    nmi.label("run_eval");
    nmi.op_u8(0xA9, 0);
    nmi.op_u24(0x8F, END_TRIGGER_ADDR);

    // 1. ending_ngplus (priority 20): clear_count >= 1 && (flags & 0b101 == 0b101)
    nmi.op_u24(0xAF, END_CLEAR_COUNT_ADDR);
    nmi.branch(0xF0, "check_alpha");
    nmi.op_u24(0xAF, END_FLAG_MASK_ADDR);
    nmi.op_u8(0x29, 0x05);
    nmi.op_u8(0xC9, 0x05);
    nmi.branch(0xD0, "check_alpha");
    nmi.op_u8(0xA9, 3);
    nmi.jmp_abs_label("store_code");

    // 2. ending_alpha (priority 10, tie-break before beta): companion && flag_a && !flag_b
    nmi.label("check_alpha");
    nmi.op_u24(0xAF, END_HAS_COMPANION_ADDR);
    nmi.branch(0xF0, "pick_fallback");
    nmi.op_u24(0xAF, END_FLAG_MASK_ADDR);
    nmi.op_u8(0x29, 0x03);
    nmi.op_u8(0xC9, 0x01);
    nmi.branch(0xD0, "check_beta");
    nmi.op_u8(0xA9, 1);
    nmi.jmp_abs_label("store_code");

    // 3. ending_beta (priority 10): companion && flag_a
    nmi.label("check_beta");
    nmi.op_u24(0xAF, END_FLAG_MASK_ADDR);
    nmi.op_u8(0x29, 0x01);
    nmi.op_u8(0xC9, 0x01);
    nmi.branch(0xD0, "pick_fallback");
    nmi.op_u8(0xA9, 2);
    nmi.jmp_abs_label("store_code");

    nmi.label("pick_fallback");
    nmi.op_u8(0xA9, 4);

    nmi.label("store_code");
    nmi.op_u24(0x8F, END_OUT_CODE_ADDR);

    nmi.label("nmi_end");
    nmi.op_u16(0xAD, 0x4210);
    nmi.op(0x40);

    let nmi_bytes = nmi.finish();
    build_hirom_4mb(
        "PENDULUM ENDING",
        &[(CODE_ORG, &boot_bytes), (NMI_ORG, &nmi_bytes)],
        CODE_ORG,
        NMI_ORG,
    )
}

/// Returns 8 branching ending resolution 65C816 model-check cases.
pub fn default_ending_resolution_cases() -> Vec<EndingResolutionCase> {
    vec![
        EndingResolutionCase {
            label: "ending_fallback_clean_run".to_string(),
            flag_a: false,
            flag_b: false,
            flag_c: false,
            has_companion: false,
            clear_count: 0,
        },
        EndingResolutionCase {
            label: "ending_alpha_wins_tie_over_beta".to_string(),
            flag_a: true,
            flag_b: false,
            flag_c: false,
            has_companion: true,
            clear_count: 0,
        },
        EndingResolutionCase {
            label: "ending_beta_when_flag_b_forbids_alpha".to_string(),
            flag_a: true,
            flag_b: true,
            flag_c: false,
            has_companion: true,
            clear_count: 0,
        },
        EndingResolutionCase {
            label: "missing_companion_drops_to_fallback".to_string(),
            flag_a: true,
            flag_b: false,
            flag_c: false,
            has_companion: false,
            clear_count: 0,
        },
        EndingResolutionCase {
            label: "ng_plus_blocked_when_clear_count_zero".to_string(),
            flag_a: true,
            flag_b: true,
            flag_c: true,
            has_companion: true,
            clear_count: 0,
        },
        EndingResolutionCase {
            label: "ng_plus_unlocks_at_clear_count_one".to_string(),
            flag_a: true,
            flag_b: true,
            flag_c: true,
            has_companion: true,
            clear_count: 1,
        },
        EndingResolutionCase {
            label: "ng_plus_ignores_optional_companion".to_string(),
            flag_a: true,
            flag_b: false,
            flag_c: true,
            has_companion: false,
            clear_count: 2,
        },
        EndingResolutionCase {
            label: "flag_c_without_flag_a_uses_fallback".to_string(),
            flag_a: false,
            flag_b: false,
            flag_c: true,
            has_companion: true,
            clear_count: 3,
        },
    ]
}

fn eval_core_ending_code(base_db: &GameDatabase, case: &EndingResolutionCase) -> u8 {
    let mut db = base_db.clone();
    for flag_id in ["flag_a", "flag_b", "flag_c"] {
        db.flags.insert(
            flag_id.to_string(),
            FlagDef {
                description: flag_id.to_string(),
                default_value: false,
                legacy_address: None,
            },
        );
    }
    let hero = db.characters["hero.traveler"].clone();
    db.characters
        .entry("hero.companion".to_string())
        .or_insert(hero);

    db.endings.clear();
    let make_ending = |title: &str,
                       priority: i32,
                       req: &[&str],
                       forbid: &[&str],
                       party: &[&str],
                       min_clear_count: u8| EndingDef {
        title: title.to_string(),
        subtitle: String::new(),
        priority,
        required_flags: req.iter().map(|s| (*s).to_string()).collect(),
        forbidden_flags: forbid.iter().map(|s| (*s).to_string()).collect(),
        required_party: party.iter().map(|s| (*s).to_string()).collect(),
        min_clear_count,
        epilogue_lines: vec![title.to_string()],
        credits: vec!["Pendulum".to_string()],
        music: None,
        unlocks_new_game_plus: true,
    };
    db.endings.insert(
        "ending_alpha".to_string(),
        make_ending(
            "Alpha",
            10,
            &["flag_a"],
            &["flag_b"],
            &["hero.companion"],
            0,
        ),
    );
    db.endings.insert(
        "ending_beta".to_string(),
        make_ending("Beta", 10, &["flag_a"], &[], &["hero.companion"], 0),
    );
    db.endings.insert(
        "ending_ngplus".to_string(),
        make_ending("NG+", 20, &["flag_a", "flag_c"], &[], &[], 1),
    );
    db.endings.insert(
        "ending_fallback".to_string(),
        make_ending("Fallback", 0, &[], &[], &[], 0),
    );

    let mut sim = WorldSim::new(db).expect("boot ending world sim");
    let mut save = sim.to_save_data();
    save.flags.insert("flag_a".to_string(), case.flag_a);
    save.flags.insert("flag_b".to_string(), case.flag_b);
    save.flags.insert("flag_c".to_string(), case.flag_c);
    save.party = vec!["hero.traveler".to_string()];
    save.roster = if case.has_companion {
        vec!["hero.traveler".to_string(), "hero.companion".to_string()]
    } else {
        vec!["hero.traveler".to_string()]
    };
    save.clear_count = case.clear_count;
    sim.restore_save(&save).expect("restore ending save");

    match sim.resolve_ending().map(|(id, _)| id).as_deref() {
        Some("ending_alpha") => 1,
        Some("ending_beta") => 2,
        Some("ending_ngplus") => 3,
        Some("ending_fallback") => 4,
        _ => 0,
    }
}

/// Evaluates branching campaign ending resolution on both the synthetic 65C816 model and `WorldSim`.
pub fn run_ending_resolution_model_check(
    oracle: &mut SnesOracle,
    cases: &[EndingResolutionCase],
) -> Result<ModelCheckReport, CpuError> {
    let base_db = load_sandbox_db();
    let mut report = ModelCheckReport {
        frames_checked: 0,
        checks_passed: 0,
        mismatches: Vec::new(),
    };

    for case in cases {
        let mask =
            u8::from(case.flag_a) | (u8::from(case.flag_b) << 1) | (u8::from(case.flag_c) << 2);
        oracle.bus_mut().write_u8(END_FLAG_MASK_ADDR, mask);
        oracle
            .bus_mut()
            .write_u8(END_HAS_COMPANION_ADDR, u8::from(case.has_companion));
        oracle
            .bus_mut()
            .write_u8(END_CLEAR_COUNT_ADDR, case.clear_count);
        oracle.bus_mut().write_u8(END_TRIGGER_ADDR, 1);

        oracle.step_frame(0, DEFAULT_FRAME_MAX_STEPS)?;
        let oracle_code = oracle.bus().peek_u8(END_OUT_CODE_ADDR);
        let core_code = eval_core_ending_code(&base_db, case);

        if oracle_code == core_code {
            report.checks_passed += 1;
        } else {
            report.mismatches.push(ModelCheckMismatch::BattleOutcome {
                case_label: case.label.clone(),
                oracle_kind: oracle_code,
                core_kind: core_code,
            });
        }
        report.frames_checked += 1;
    }

    Ok(report)
}

/// Builds a clean-room 4 MiB synthetic HiROM evaluating enemy AI turn and counter rules on 65C816.
pub fn build_enemy_ai_model_test_rom() -> Vec<u8> {
    let boot_bytes = build_wai_boot();
    let mut nmi = Asm65816::new(NMI_ORG);

    nmi.op_u8(0xE2, 0x20); // SEP #$20
    nmi.op_u24(0xAF, AI_TRIGGER_ADDR);
    nmi.branch(0xD0, "run_eval");
    nmi.jmp_abs_label("nmi_end");

    nmi.label("run_eval");
    nmi.op_u8(0xA9, 0);
    nmi.op_u24(0x8F, AI_TRIGGER_ADDR);

    nmi.op_u24(0xAF, AI_IS_COUNTER_ADDR);
    nmi.branch(0xF0, "eval_turn_rules");
    nmi.jmp_abs_label("eval_counter_rules");

    // Turn rule 0: rule0_cd == 0 && hp * 100 < max_hp * 50 -> code 1
    nmi.label("eval_turn_rules");
    nmi.op_u24(0xAF, AI_RULE0_CD_ADDR);
    nmi.branch(0xD0, "check_turn_rule1");
    nmi.op_u8(0xC2, 0x20); // REP #$20
    nmi.op_u24(0xAF, AI_HP_ADDR);
    nmi.op_u8(0x85, 0x1C);
    nmi.op_u8(0xE2, 0x20);
    nmi.op_u8(0xA9, 100);
    nmi.op_u8(0x85, 0x1E);
    nmi.jsr_abs_label("mul_16_by_8");
    nmi.op_u8(0xA5, 0x20);
    nmi.op_u8(0x85, 0x24);
    nmi.op_u8(0xA5, 0x22);
    nmi.op_u8(0x85, 0x26);
    nmi.op_u24(0xAF, AI_MAX_HP_ADDR);
    nmi.op_u8(0x85, 0x1C);
    nmi.op_u8(0xE2, 0x20);
    nmi.op_u8(0xA9, 50);
    nmi.op_u8(0x85, 0x1E);
    nmi.jsr_abs_label("mul_16_by_8");
    nmi.op(0x38); // SEC: (hp*100) - (max_hp*50)
    nmi.op_u8(0xA5, 0x24);
    nmi.op_u8(0xE5, 0x20);
    nmi.op_u8(0xA5, 0x26);
    nmi.op_u8(0xE5, 0x22);
    nmi.op_u8(0xE2, 0x20); // preserve carry via SEP
    nmi.branch(0xB0, "check_turn_rule1"); // >= 50% -> skip rule 0
    nmi.op_u8(0xA9, 1);
    nmi.jmp_abs_label("store_ai");

    // Turn rule 1: turns_taken % 3 == 1 -> code 2, else code 0
    nmi.label("check_turn_rule1");
    nmi.op_u8(0xC2, 0x20);
    nmi.op_u24(0xAF, AI_TURNS_ADDR);
    nmi.label("mod3_loop");
    nmi.op_u16(0xC9, 3);
    nmi.branch(0x90, "mod3_done");
    nmi.op(0x38);
    nmi.op_u16(0xE9, 3);
    nmi.branch(0x80, "mod3_loop");
    nmi.label("mod3_done");
    nmi.op_u16(0xC9, 1);
    nmi.op_u8(0xE2, 0x20); // preserves Z
    nmi.branch(0xD0, "emit_zero");
    nmi.op_u8(0xA9, 2);
    nmi.jmp_abs_label("store_ai");

    // Counter rules: c0 Fire if cd==0 -> 1; c1 Physical -> 2; c2 OnDamaged -> 3
    nmi.label("eval_counter_rules");
    nmi.op_u24(0xAF, AI_COUNTER0_CD_ADDR);
    nmi.branch(0xD0, "check_counter1");
    nmi.op_u24(0xAF, AI_HIT_ELEM_ADDR);
    nmi.op_u8(0xC9, 3); // Fire
    nmi.branch(0xD0, "check_counter1");
    nmi.op_u8(0xA9, 1);
    nmi.jmp_abs_label("store_ai");

    nmi.label("check_counter1");
    nmi.op_u24(0xAF, AI_HIT_ELEM_ADDR);
    nmi.branch(0xD0, "emit_three"); // 0 == Physical
    nmi.op_u8(0xA9, 2);
    nmi.jmp_abs_label("store_ai");

    nmi.label("emit_three");
    nmi.op_u8(0xA9, 3);
    nmi.jmp_abs_label("store_ai");

    nmi.label("emit_zero");
    nmi.op_u8(0xA9, 0);

    nmi.label("store_ai");
    nmi.op_u24(0x8F, AI_OUT_CODE_ADDR);

    nmi.label("nmi_end");
    nmi.op_u16(0xAD, 0x4210);
    nmi.op(0x40);

    emit_mul_16_by_8(&mut nmi);

    let nmi_bytes = nmi.finish();
    build_hirom_4mb(
        "PENDULUM ENEMY AI",
        &[(CODE_ORG, &boot_bytes), (NMI_ORG, &nmi_bytes)],
        CODE_ORG,
        NMI_ORG,
    )
}

fn emit_mul_16_by_8(nmi: &mut Asm65816) {
    // Expects 8-bit A; multiplies 16-bit DP $1C by 8-bit DP $1E -> 32-bit in $22:$20 (16-bit A on return).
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
    nmi.op(0xEB); // XBA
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
}

/// Returns 8 enemy AI turn/counter 65C816 model-check cases.
pub fn default_enemy_ai_model_cases() -> Vec<EnemyAiModelCase> {
    vec![
        EnemyAiModelCase {
            label: "turn_fallback_full_hp_turn0".to_string(),
            is_counter: false,
            hit_element: Element::Physical,
            hp: 100,
            max_hp: 100,
            ai_turns_taken: 0,
            rule0_cooldown: 0,
            counter0_cooldown: 0,
        },
        EnemyAiModelCase {
            label: "turn_modulo_every3_offset1".to_string(),
            is_counter: false,
            hit_element: Element::Physical,
            hp: 100,
            max_hp: 100,
            ai_turns_taken: 1,
            rule0_cooldown: 0,
            counter0_cooldown: 0,
        },
        EnemyAiModelCase {
            label: "turn_hp_below_50_strict_fires".to_string(),
            is_counter: false,
            hit_element: Element::Physical,
            hp: 49,
            max_hp: 100,
            ai_turns_taken: 0,
            rule0_cooldown: 0,
            counter0_cooldown: 0,
        },
        EnemyAiModelCase {
            label: "turn_hp_exact_50pct_boundary_skips".to_string(),
            is_counter: false,
            hit_element: Element::Physical,
            hp: 50,
            max_hp: 100,
            ai_turns_taken: 2,
            rule0_cooldown: 0,
            counter0_cooldown: 0,
        },
        EnemyAiModelCase {
            label: "turn_rule0_cooldown_falls_to_modulo".to_string(),
            is_counter: false,
            hit_element: Element::Physical,
            hp: 40,
            max_hp: 100,
            ai_turns_taken: 4,
            rule0_cooldown: 1,
            counter0_cooldown: 0,
        },
        EnemyAiModelCase {
            label: "counter_fire_element_fires_barrier".to_string(),
            is_counter: true,
            hit_element: Element::Fire,
            hp: 400,
            max_hp: 400,
            ai_turns_taken: 0,
            rule0_cooldown: 0,
            counter0_cooldown: 0,
        },
        EnemyAiModelCase {
            label: "counter_fire_cooldown_falls_to_on_damaged".to_string(),
            is_counter: true,
            hit_element: Element::Fire,
            hp: 400,
            max_hp: 400,
            ai_turns_taken: 0,
            rule0_cooldown: 0,
            counter0_cooldown: 1,
        },
        EnemyAiModelCase {
            label: "counter_physical_hit_fires_protect".to_string(),
            is_counter: true,
            hit_element: Element::Physical,
            hp: 400,
            max_hp: 400,
            ai_turns_taken: 0,
            rule0_cooldown: 0,
            counter0_cooldown: 0,
        },
    ]
}

fn eval_core_enemy_ai_code(base_db: &GameDatabase, case: &EnemyAiModelCase) -> u8 {
    let mut db = base_db.clone();
    db.techs.insert(
        "tech.model_fire".to_string(),
        TechDef {
            name: "Model Fire".to_string(),
            kind: TechKind::Single,
            mp_cost: 0,
            power: 8,
            aoe: AoeGeometry::Single,
            participants: vec!["hero.traveler".to_string()],
            required_techs: Vec::new(),
            participant_mp_costs: vec![0],
            element: Element::Fire,
            inflicts_status: Vec::new(),
            cures_status: Vec::new(),
            description: String::new(),
            is_heal: false,
            revive: false,
            targets_allies: false,
            is_magic: true,
            steals_item: false,
            hit_count: 1,
        },
    );
    if let Some(hero) = db.characters.get_mut("hero.traveler")
        && !hero.starting_techs.contains(&"tech.model_fire".to_string())
    {
        hero.starting_techs.push("tech.model_fire".to_string());
    }

    db.enemy_ai.insert(
        "ai.model".to_string(),
        EnemyAiDef {
            turn_rules: vec![
                EnemyAiRule {
                    condition: EnemyAiCondition::HpBelowPct { pct: 50 },
                    action: EnemyAiAction::Skill {
                        label: "Desperation".to_string(),
                        power: 20,
                        element: Element::Physical,
                        aoe: AoeGeometry::Single,
                        target: EnemyTargetPolicy::LowestHp,
                        inflicts_status: Vec::new(),
                    },
                    cooldown_turns: 2,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::TurnModulo {
                        every: 3,
                        offset: 1,
                    },
                    action: EnemyAiAction::Skill {
                        label: "Cyclone".to_string(),
                        power: 16,
                        element: Element::Lightning,
                        aoe: AoeGeometry::AllScreen,
                        target: EnemyTargetPolicy::AllParty,
                        inflicts_status: Vec::new(),
                    },
                    cooldown_turns: 0,
                },
            ],
            counter_rules: vec![
                EnemyAiRule {
                    condition: EnemyAiCondition::OnElementHit {
                        element: Element::Fire,
                    },
                    action: EnemyAiAction::Buff {
                        label: "Flame Guard".to_string(),
                        statuses: vec![StatusEffect::Barrier],
                        target: EnemyTargetPolicy::SelfTarget,
                    },
                    cooldown_turns: 1,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::OnPhysicalHit,
                    action: EnemyAiAction::Buff {
                        label: "Riposte Guard".to_string(),
                        statuses: vec![StatusEffect::Protect],
                        target: EnemyTargetPolicy::SelfTarget,
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::OnDamaged,
                    action: EnemyAiAction::Buff {
                        label: "Quick Counter".to_string(),
                        statuses: vec![StatusEffect::Haste],
                        target: EnemyTargetPolicy::SelfTarget,
                    },
                    cooldown_turns: 0,
                },
            ],
        },
    );

    db.enemies.insert(
        "enemy.model_ai".to_string(),
        EnemyDef {
            name: "Model Automaton".to_string(),
            sprite: "slime".to_string(),
            level: 5,
            stats: CharacterStats {
                hp: u32::from(case.max_hp),
                mp: 0,
                power: 10,
                speed: 10,
                magic: 10,
                defense: 4,
                magic_defense: 4,
            },
            stamina: 0,
            hit: 0,
            evade: 0,
            exp: 0,
            gold: 0,
            tech_points: 0,
            drop_item: None,
            charm_item: None,
            elemental_affinities: BTreeMap::new(),
            status_immunities: Vec::new(),
            ai_script: Some("ai.model".to_string()),
            multipart_group: None,
            multipart_role: MultipartRole::Standard,
            protected_while_parts_alive: false,
            phase_transitions: Vec::new(),
            can_flee: true,
        },
    );

    let hero_def = db.characters["hero.traveler"].clone();
    let vitals = BTreeMap::from([(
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
    )]);

    let mut battle = BattleState::start(
        "ai_model",
        &["enemy.model_ai".to_string()],
        BattleMode::Wait,
        &["hero.traveler".to_string()],
        &vitals,
        &BTreeMap::new(),
        &[(100 * SUBPIXELS_PER_PIXEL, 100 * SUBPIXELS_PER_PIXEL)],
        Direction::Right,
        db.maps.values().next().expect("sandbox map"),
        &db,
    )
    .expect("start ai model battle");

    battle.phase = BattlePhase::Active;
    battle.enemies[0].hp = u32::from(case.hp);
    battle.enemies[0].ai_turns_taken = case.ai_turns_taken;
    let mut inv = BTreeMap::new();
    let mut sfx = Vec::new();

    if case.is_counter {
        battle.party[0].atb = pendulum_core::ATB_MAX;
        battle.enemies[0].atb = 0;
        if case.counter0_cooldown > 0 {
            battle.enemies[0]
                .counter_cooldowns
                .insert(0, case.counter0_cooldown);
        }
        let action = if case.hit_element == Element::Fire {
            PendingPartyAction::Tech("tech.model_fire".to_string())
        } else {
            PendingPartyAction::Attack
        };
        battle.active_turn_party_idx = Some(0);
        battle.menu = Some(BattleMenuFocus::TargetEnemy {
            action,
            selected_enemy: 0,
        });
        let _ = battle.tick_battle(
            InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            },
            0,
            0,
            &db,
            &mut inv,
            &mut sfx,
        );
        if battle.enemies[0].has_status(StatusEffect::Barrier) {
            1
        } else if battle.enemies[0].has_status(StatusEffect::Protect) {
            2
        } else if battle.enemies[0].has_status(StatusEffect::Haste) {
            3
        } else {
            0
        }
    } else {
        battle.party[0].atb = 0;
        battle.enemies[0].atb = pendulum_core::ATB_MAX;
        if case.rule0_cooldown > 0 {
            battle.enemies[0]
                .rule_cooldowns
                .insert(0, case.rule0_cooldown);
        }
        let _ = battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        match &battle.phase {
            BattlePhase::ActionAnim { label, .. } if label == "Desperation" => 1,
            BattlePhase::ActionAnim { label, .. } if label == "Cyclone" => 2,
            BattlePhase::ActionAnim { label, .. } if label == "Strike" => 0,
            _ => 255,
        }
    }
}

/// Evaluates enemy AI turn and counter rules across synthetic 65C816 WRAM and `BattleState`.
pub fn run_enemy_ai_model_check(
    oracle: &mut SnesOracle,
    cases: &[EnemyAiModelCase],
) -> Result<ModelCheckReport, CpuError> {
    let base_db = load_sandbox_db();
    let mut report = ModelCheckReport {
        frames_checked: 0,
        checks_passed: 0,
        mismatches: Vec::new(),
    };

    for case in cases {
        let elem_code = match case.hit_element {
            Element::Physical => 0u8,
            Element::Fire => 3u8,
            _ => 1u8,
        };
        oracle
            .bus_mut()
            .write_u8(AI_IS_COUNTER_ADDR, u8::from(case.is_counter));
        oracle.bus_mut().write_u8(AI_HIT_ELEM_ADDR, elem_code);
        oracle.bus_mut().write_u16(AI_HP_ADDR, case.hp);
        oracle.bus_mut().write_u16(AI_MAX_HP_ADDR, case.max_hp);
        oracle
            .bus_mut()
            .write_u16(AI_TURNS_ADDR, case.ai_turns_taken);
        oracle
            .bus_mut()
            .write_u8(AI_RULE0_CD_ADDR, case.rule0_cooldown.min(255) as u8);
        oracle
            .bus_mut()
            .write_u8(AI_COUNTER0_CD_ADDR, case.counter0_cooldown.min(255) as u8);
        oracle.bus_mut().write_u8(AI_TRIGGER_ADDR, 1);

        oracle.step_frame(0, DEFAULT_FRAME_MAX_STEPS)?;
        let oracle_code = oracle.bus().peek_u8(AI_OUT_CODE_ADDR);
        let core_code = eval_core_enemy_ai_code(&base_db, case);

        if oracle_code == core_code {
            report.checks_passed += 1;
        } else {
            report.mismatches.push(ModelCheckMismatch::BattleOutcome {
                case_label: case.label.clone(),
                oracle_kind: oracle_code,
                core_kind: core_code,
            });
        }
        report.frames_checked += 1;
    }

    Ok(report)
}
