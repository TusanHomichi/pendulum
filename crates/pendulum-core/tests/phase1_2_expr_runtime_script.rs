//! Integration tests for Phase 1 (`kit-expr` formulas & rule tables in pack
//! `rules/*.json`) and Phase 2 (`kit-runtime` hooks/providers/commands,
//! `kit-script` deterministic coroutines, and `kit-state` persistent mod state).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kit_expr::{CompileLimits, HostRegistry, Signature, ValTy, compile};
use kit_pack::manifest::PackId;
use kit_pack::saves::{SaveCause, SaveScope};
use kit_runtime::{
    CommandError, HookError, HookId, HookMeta, HookPhase, PackOrderGraph, ProviderError,
    ProviderSlotId, ProviderSource, RuntimeBudget,
};
use kit_script::{
    Instr, SchedulerBudget, ScriptBudget, ScriptError, ScriptProgram, ScriptVal, YieldKind,
};
use kit_state::{PairedSlotPaths, StateKey, StateLimits, commit_paired, read_paired_readonly};
use pendulum_core::{
    BattleMode, BattlePhase, BattleState, CAP_MOD_STATE_READ, CAP_MOD_STATE_WRITE, CAP_SIM_AUDIO,
    CAP_SIM_BATTLE, CAP_SIM_DIALOGUE, CAP_SIM_ECONOMY, ContentError, ContentStack, Direction,
    ElementalOutcome, HOOK_BATTLE_DAMAGE, HOOK_BATTLE_TURN, HookInstallError, InputFrame,
    PROVIDER_BATTLE_DAMAGE, PROVIDER_PROGRESSION, PendulumHook, PendulumHookEvent,
    PendulumModCommand, PendulumModRuntime, PendulumProvider, PendulumScriptOp,
    ProviderInstallError, PushCommandError, SLOT_ATB_INCREMENT, SLOT_EXP_FOR_NEXT_LEVEL,
    SLOT_PHYSICAL_DAMAGE, WorldSim, pendulum_host_capabilities, physical_attack_raw_damage,
    resolve_elemental_damage, validate_packs,
};
use pendulum_schema::Element;
use serde_json::json;

struct TempPack(PathBuf);

impl TempPack {
    fn overlay(id: &str, extra_manifest: serde_json::Value, files: &[(&str, &str)]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pendulum-p12-{id}-{}-{nanos}", std::process::id()));
        let mut manifest = json!({
            "schema_version": 1,
            "id": id,
            "name": id,
            "version": "0.1.0",
            "kind": "overlay",
            "requires": {"sandbox": "*"}
        });
        for (k, v) in extra_manifest.as_object().expect("manifest object") {
            manifest[k] = v.clone();
        }
        write(&dir.join("mod.json"), &manifest.to_string());
        for (rel, body) in files {
            write(&dir.join(rel), body);
        }
        Self(dir)
    }
}

impl Drop for TempPack {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().expect("parent dir")).expect("mkdir");
    fs::write(path, body).expect("write file");
}

fn sandbox_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox")
}

fn start_sandbox_battle(db: &pendulum_core::GameDatabase) -> BattleState {
    let sim = WorldSim::new(db.clone()).expect("boot sim");
    let enemy_id = db
        .enemies
        .keys()
        .next()
        .expect("sandbox has an enemy")
        .clone();
    let party_starts = vec![(
        sim.player_pos_px().0 as i32 * 256,
        sim.player_pos_px().1 as i32 * 256,
    )];
    let party_vitals: BTreeMap<String, pendulum_core::PartyVitals> = sim
        .party()
        .iter()
        .filter_map(|id| sim.party_vitals(id).map(|v| (id.clone(), v.clone())))
        .collect();
    let equipment: BTreeMap<String, pendulum_core::EquipmentLoadout> = sim
        .party()
        .iter()
        .map(|id| (id.clone(), sim.equipment(id)))
        .collect();
    let mut battle = BattleState::start(
        "p12_battle",
        &[enemy_id],
        BattleMode::Wait,
        sim.party(),
        &party_vitals,
        &equipment,
        &party_starts,
        Direction::Down,
        sim.current_map(),
        db,
    )
    .expect("start battle");
    // Skip intro cleanly to Active phase.
    let mut inv = sim.inventory().clone();
    let mut sfx = Vec::new();
    for _ in 0..40 {
        if matches!(battle.phase, BattlePhase::Active) {
            break;
        }
        battle.tick_battle(InputFrame::default(), 0, 0, db, &mut inv, &mut sfx);
    }
    assert!(matches!(battle.phase, BattlePhase::Active));
    battle
}

#[test]
fn unoverridden_pack_preserves_exact_vanilla_compiled_rust_defaults() {
    let stack = ContentStack::mount([sandbox_dir()]).expect("mount sandbox");
    let db = stack.load_database().expect("load sandbox db");

    assert!(db.rules.is_empty());
    assert_eq!(db.rules.formula_count(), 0);
    assert_eq!(db.rules.rule_table_count(), 0);

    // Every formula helper matches the compiled Rust vanilla formula bit-for-bit.
    for power in [1u16, 12, 40, 99] {
        for defense in [0u16, 10, 64, 255] {
            assert_eq!(
                db.rules.physical_damage(power, defense),
                physical_attack_raw_damage(power, defense)
            );
        }
    }
    assert_eq!(db.rules.crit_damage(37, 20, 15), 74);
    assert_eq!(db.rules.evade_chance_pct(10, 25), 15);
    assert_eq!(db.rules.evade_chance_pct(10, 90), 50);
    assert_eq!(db.rules.evade_chance_pct(0, 50), 0);
    assert_eq!(db.rules.atb_increment(12, false, false), 12);
    assert_eq!(db.rules.atb_increment(12, true, false), 6);
    assert_eq!(db.rules.atb_increment(12, false, true), 24);
    assert_eq!(db.rules.exp_for_next_level(3, 0), 180);
    assert_eq!(db.rules.exp_for_next_level(3, 75), 75);

    let battle = start_sandbox_battle(&db);
    assert_eq!(
        resolve_elemental_damage(40, Element::Physical, &battle.enemies[0], false),
        ElementalOutcome::Damage(40)
    );
}

#[test]
fn overlay_formula_and_rule_table_overrides_change_battle_deterministically_and_isolate_saves() {
    let rules_json = json!({
        "formulas": {
            "battle.physical_damage": "max(1, power * 5 - defense)",
            "battle.atb_increment": "if is_haste { speed * 3 } else { speed * 2 }",
            "progression.exp_for_next_level": "level * 10"
        },
        "rule_tables": {
            "battle.elemental_modifier_pct": [
                { "id": "super_weak", "priority": 20, "when": "affinity == \"weak\"", "value": "300" },
                { "id": "default_normal", "priority": 10, "when": "affinity == \"normal\"", "value": "100" }
            ],
            "battle.ai_policy": [
                { "id": "first_turn_wait", "priority": 50, "when": "turn == 0", "value": "\"wait\"" }
            ]
        }
    });
    let mod_pack = TempPack::overlay(
        "hard_rules",
        json!({}),
        &[("patches/rules/combat.json", &rules_json.to_string())],
    );

    let stack_a = ContentStack::mount([sandbox_dir(), mod_pack.0.clone()]).expect("mount a");
    let stack_b = ContentStack::mount([sandbox_dir(), mod_pack.0.clone()]).expect("mount b");

    // Rules documents are gameplay-affecting and isolate saves via kit-pack.
    let save_plan = stack_a.save_plan();
    assert!(matches!(save_plan.scope, SaveScope::Profile { .. }));
    let hard_id = PackId::new("hard_rules").unwrap();
    let (_, causes) = save_plan
        .affecting
        .iter()
        .find(|(id, _)| *id == hard_id)
        .expect("hard_rules must isolate saves");
    assert!(
        causes.iter().any(
            |c| matches!(c, SaveCause::Added { target } if target.as_str() == "rules/combat.json")
        ),
        "expected SaveCause::Added for rules/combat.json, got {causes:?}"
    );

    let db_a = stack_a.load_database().expect("load db a");
    let db_b = stack_b.load_database().expect("load db b");
    assert_eq!(db_a.rules.formula_count(), 3);
    assert_eq!(db_a.rules.rule_table_count(), 2);
    assert!(db_a.rules.has_formula(SLOT_PHYSICAL_DAMAGE));
    assert!(db_a.rules.has_formula(SLOT_ATB_INCREMENT));
    assert!(db_a.rules.has_formula(SLOT_EXP_FOR_NEXT_LEVEL));

    // Verify formula override changes physical damage vs vanilla.
    let vanilla_db = ContentStack::mount([sandbox_dir()])
        .expect("mount vanilla")
        .load_database()
        .expect("load vanilla");
    let mut battle_vanilla = start_sandbox_battle(&vanilla_db);
    let mut battle_mod_a = start_sandbox_battle(&db_a);
    let mut battle_mod_b = start_sandbox_battle(&db_b);

    // 1. ATB override ticks 2x faster on modded battle than vanilla.
    let mut inv_v = BTreeMap::new();
    let mut inv_a = BTreeMap::new();
    let mut inv_b = BTreeMap::new();
    let mut sfx = Vec::new();
    battle_vanilla.party[0].atb = 0;
    battle_mod_a.party[0].atb = 0;
    battle_mod_b.party[0].atb = 0;
    battle_vanilla.tick_battle(
        InputFrame::default(),
        0,
        0,
        &vanilla_db,
        &mut inv_v,
        &mut sfx,
    );
    battle_mod_a.tick_battle(InputFrame::default(), 0, 0, &db_a, &mut inv_a, &mut sfx);
    battle_mod_b.tick_battle(InputFrame::default(), 0, 0, &db_b, &mut inv_b, &mut sfx);
    assert_eq!(battle_mod_a.party[0].atb, battle_vanilla.party[0].atb * 2);
    assert_eq!(battle_mod_a.party[0].atb, battle_mod_b.party[0].atb);

    // 2. Physical attack uses overridden formula `max(1, power * 5 - defense)`.
    let enemy_def = battle_mod_a.enemies[0].defense;
    let hero_pow = battle_mod_a.party[0].power;
    let expected_mod_dmg = (i64::from(hero_pow) * 5 - i64::from(enemy_def)).max(1) as u32;
    let expected_vanilla_dmg = physical_attack_raw_damage(hero_pow, enemy_def);
    assert_ne!(expected_mod_dmg, expected_vanilla_dmg);

    for (battle, db, inv) in [
        (&mut battle_vanilla, &vanilla_db, &mut inv_v),
        (&mut battle_mod_a, &db_a, &mut inv_a),
        (&mut battle_mod_b, &db_b, &mut inv_b),
    ] {
        battle.enemies[0].hp = 500;
        battle.enemies[0].max_hp = 500;
        battle.enemies[0].evade = 0;
        battle.party[0].crit_rate = 0;
        battle.party[0].atb = pendulum_core::ATB_MAX;
        battle.enemies[0].atb = 0;
        // Tick once so party[0] enters Command menu, confirm Attack, confirm enemy 0.
        battle.tick_battle(InputFrame::default(), 0, 0, db, inv, &mut sfx);
        let confirm = InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        };
        battle.tick_battle(confirm, 0, 0, db, inv, &mut sfx);
        battle.tick_battle(InputFrame::default(), 0, 0, db, inv, &mut sfx);
        battle.tick_battle(confirm, 0, 0, db, inv, &mut sfx);
    }

    assert_eq!(500 - battle_vanilla.enemies[0].hp, expected_vanilla_dmg);
    assert_eq!(500 - battle_mod_a.enemies[0].hp, expected_mod_dmg);
    assert_eq!(battle_mod_a.enemies[0].hp, battle_mod_b.enemies[0].hp);

    // 3. Elemental rule table returns 300% on Weak.
    assert_eq!(
        db_a.rules.eval_elemental_modifier_pct(
            pendulum_schema::ElementAffinity::Weak,
            false,
            false,
            false,
            false
        ),
        Some(300)
    );

    // 4. AI policy rule table forces enemy turn 0 to execute "Wait".
    let mut ai_battle = start_sandbox_battle(&db_a);
    ai_battle.party[0].atb = 0;
    ai_battle.enemies[0].atb = pendulum_core::ATB_MAX;
    ai_battle.enemies[0].ai_turns_taken = 0;
    let hero_hp_before = ai_battle.party[0].hp;
    ai_battle.tick_battle(InputFrame::default(), 0, 0, &db_a, &mut inv_a, &mut sfx);
    assert_eq!(ai_battle.party[0].hp, hero_hp_before);
    assert!(
        matches!(&ai_battle.phase, BattlePhase::ActionAnim { label, .. } if label == "Wait"),
        "expected Wait action from battle.ai_policy rule table, got {:?}",
        ai_battle.phase
    );

    // 5. Progression override (`level * 10`) lowers level-up EXP threshold in WorldSim.
    let sim_mod = WorldSim::new(db_a).expect("sim mod");
    let hero_id = sim_mod.party()[0].clone();
    let status = sim_mod.character_status(&hero_id).expect("hero status");
    assert_eq!(status.exp_to_next, u32::from(status.level) * 10);
}

#[test]
fn invalid_rules_syntax_types_and_unknown_slots_fail_closed_in_mount_and_validate() {
    let bad_rules = json!({
        "formulas": {
            "battle.phys_dmg": "power + 1",
            "battle.physical_damage": "true",
            "battle.atb_increment": "speed + unknown_var"
        },
        "rule_tables": {
            "battle.ai_pol": [
                { "value": "\"wait\"" }
            ],
            "battle.ai_policy": [
                { "id": "bad_when", "priority": 10, "when": "123", "value": "\"wait\"" }
            ]
        }
    });
    let bad_pack = TempPack::overlay(
        "bad_rules",
        json!({}),
        &[("patches/rules/broken.json", &bad_rules.to_string())],
    );

    // Mount -> load_database fails closed with ContentError::Rules.
    let stack = ContentStack::mount([sandbox_dir(), bad_pack.0.clone()]).expect("pack shape ok");
    let err = stack
        .load_database()
        .expect_err("invalid expressions must fail load_database");
    assert!(
        matches!(err, ContentError::Rules { ref issues } if issues.len() >= 4),
        "expected ContentError::Rules with all collected issues, got {err:?}"
    );

    // `validate_packs` reports crisp located `vfs.rules` diagnostics with hints.
    let report = validate_packs([sandbox_dir(), bad_pack.0.clone()]);
    assert!(!report.is_ok());
    let rule_diags: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.code == "vfs.rules")
        .collect();
    assert!(rule_diags.len() >= 4, "{rule_diags:?}");
    let expected_file = bad_pack.0.join("patches/rules/broken.json");
    assert!(
        rule_diags
            .iter()
            .all(|d| d.file.as_deref() == Some(expected_file.as_path())),
        "{rule_diags:?}"
    );
    let combined: String = rule_diags
        .iter()
        .map(|d| d.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(combined.contains("battle.physical_damage"), "{combined}");
    assert!(combined.contains("battle.ai_policy"), "{combined}");
    assert!(combined.contains("unknown_var"), "{combined}");
}

#[test]
fn cross_overlay_rule_conflicts_refuse_unordered_and_accept_load_after() {
    let rules_a = json!({
        "formulas": { "battle.physical_damage": "max(1, power * 4 - defense)" }
    });
    let rules_b = json!({
        "formulas": { "battle.physical_damage": "max(1, power * 6 - defense)" }
    });

    // 1. Unordered overlays claiming the same formula slot in different files -> refused.
    let mod_a = TempPack::overlay(
        "rules_a",
        json!({}),
        &[("patches/rules/a.json", &rules_a.to_string())],
    );
    let mod_b_unordered = TempPack::overlay(
        "rules_b",
        json!({}),
        &[("patches/rules/b.json", &rules_b.to_string())],
    );
    let report = validate_packs([sandbox_dir(), mod_a.0.clone(), mod_b_unordered.0.clone()]);
    assert!(!report.is_ok());
    assert!(
        report.diagnostics.iter().any(|d| d.code == "vfs.conflict"),
        "expected vfs.conflict diagnostic, got {:?}",
        report.diagnostics
    );
    let stack = ContentStack::mount([sandbox_dir(), mod_a.0.clone(), mod_b_unordered.0.clone()])
        .expect("files distinct");
    assert!(matches!(
        stack.load_database(),
        Err(ContentError::Rules { .. })
    ));

    // 2. Ordering `rules_b` via `load_after: ["rules_a"]` resolves cleanly with `rules_b` winning.
    let mod_b_ordered = TempPack::overlay(
        "rules_b_ordered",
        json!({"load_after": ["rules_a"]}),
        &[("patches/rules/b.json", &rules_b.to_string())],
    );
    let report_ok = validate_packs([sandbox_dir(), mod_a.0.clone(), mod_b_ordered.0.clone()]);
    assert!(report_ok.is_ok(), "{}", report_ok.format_human());
    let db = ContentStack::mount([sandbox_dir(), mod_a.0.clone(), mod_b_ordered.0.clone()])
        .expect("mount ordered")
        .load_database()
        .expect("compile ordered rules");
    assert_eq!(db.rules.physical_damage(10, 5), 55); // 10 * 6 - 5

    // 3. Intra-pack duplicate formula claim fails closed with `vfs.duplicate_id`.
    let mod_dup = TempPack::overlay(
        "rules_dup",
        json!({}),
        &[
            ("patches/rules/first.json", &rules_a.to_string()),
            ("patches/rules/second.json", &rules_b.to_string()),
        ],
    );
    let dup_report = validate_packs([sandbox_dir(), mod_dup.0.clone()]);
    assert!(
        dup_report
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.duplicate_id"),
        "expected vfs.duplicate_id diagnostic, got {:?}",
        dup_report.diagnostics
    );
}

#[test]
fn runtime_hooks_providers_capability_commands_and_mod_state_work_end_to_end() {
    let mod_a = TempPack::overlay(
        "mod_a",
        json!({
            "capabilities": [
                CAP_MOD_STATE_READ,
                CAP_MOD_STATE_WRITE,
                CAP_SIM_AUDIO,
                CAP_SIM_BATTLE,
                CAP_SIM_DIALOGUE,
                CAP_SIM_ECONOMY
            ]
        }),
        &[],
    );
    let mod_b = TempPack::overlay(
        "mod_b",
        json!({
            "load_after": ["mod_a"],
            "capabilities": [CAP_MOD_STATE_READ, CAP_SIM_BATTLE, CAP_SIM_DIALOGUE]
        }),
        &[],
    );
    let mod_c = TempPack::overlay(
        "mod_c",
        json!({
            "capabilities": [CAP_SIM_BATTLE, CAP_SIM_DIALOGUE]
        }),
        &[],
    );

    let stack = ContentStack::mount([
        sandbox_dir(),
        mod_a.0.clone(),
        mod_b.0.clone(),
        mod_c.0.clone(),
    ])
    .expect("mount overlays with declared host capabilities");
    let db = stack.load_database().expect("load db");
    let mut sim = WorldSim::new(db).expect("boot sim");
    let mut runtime = PendulumModRuntime::from_content_stack(&stack, &pendulum_host_capabilities())
        .expect("build runtime from content stack");

    let pack_a = PackId::new("mod_a").unwrap();
    let pack_b = PackId::new("mod_b").unwrap();
    let pack_c = PackId::new("mod_c").unwrap();
    let hook_damage = HookId::new(HOOK_BATTLE_DAMAGE).unwrap();
    let hook_turn = HookId::new(HOOK_BATTLE_TURN).unwrap();

    // 1. Unordered `Replace` conflict between mod_a (layer 1) and mod_c (layer 3) fails closed.
    let err = runtime
        .install_hooks([
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 1,
                    pack: pack_a.clone(),
                    handler_id: "a_replace".to_owned(),
                    phase: HookPhase::Replace,
                    priority: 0,
                },
                PendulumHook::new(|_| Ok(())),
            ),
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 3,
                    pack: pack_c.clone(),
                    handler_id: "c_replace".to_owned(),
                    phase: HookPhase::Replace,
                    priority: 0,
                },
                PendulumHook::new(|_| Ok(())),
            ),
        ])
        .expect_err("unordered Replace hooks must conflict");
    assert!(matches!(
        err[0],
        HookInstallError::Kit(HookError::UnorderedReplaceConflict(_))
    ));

    // 2. Ordered 5-phase pipeline (`Observe -> Before -> Replace -> After`) with `mod_b`
    //    replacing `mod_a` via `load_after`.
    runtime
        .install_hooks([
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 1,
                    pack: pack_a.clone(),
                    handler_id: "a_observe".to_owned(),
                    phase: HookPhase::Observe,
                    priority: 10,
                },
                PendulumHook::new(|ctx| {
                    // Observe phase forbids mutating commands and event mutation.
                    assert!(
                        ctx.emit(PendulumModCommand::GrantGold { amount: 1 })
                            .is_err()
                    );
                    assert!(ctx.event_mut().is_err());
                    Ok(())
                }),
            ),
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 1,
                    pack: pack_a.clone(),
                    handler_id: "a_before".to_owned(),
                    phase: HookPhase::Before,
                    priority: 5,
                },
                PendulumHook::new(|ctx| {
                    if let PendulumHookEvent::BattleDamage { damage, .. } =
                        ctx.event_mut().map_err(|e| e.to_string())?
                    {
                        *damage = damage.saturating_add(10);
                    }
                    Ok(())
                }),
            ),
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 1,
                    pack: pack_a.clone(),
                    handler_id: "a_replace".to_owned(),
                    phase: HookPhase::Replace,
                    priority: 0,
                },
                PendulumHook::new(|_| Ok(())),
            ),
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 2,
                    pack: pack_b.clone(),
                    handler_id: "b_replace".to_owned(),
                    phase: HookPhase::Replace,
                    priority: 0,
                },
                PendulumHook::new(|ctx| {
                    if let PendulumHookEvent::BattleDamage { damage, .. } =
                        ctx.event_mut().map_err(|e| e.to_string())?
                    {
                        *damage = damage.saturating_mul(2);
                    }
                    ctx.emit(PendulumModCommand::EmitNotice {
                        text: "mod_b replaced damage".to_owned(),
                    })
                    .map_err(|e| e.to_string())
                }),
            ),
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 1,
                    pack: pack_a.clone(),
                    handler_id: "a_after".to_owned(),
                    phase: HookPhase::After,
                    priority: 0,
                },
                PendulumHook::new(|ctx| {
                    ctx.emit(PendulumModCommand::SetFlag {
                        key: "mod_a:struck".to_owned(),
                        value: true,
                    })
                    .map_err(|e| e.to_string())?;
                    ctx.emit(PendulumModCommand::SetVar {
                        key: "mod_a:hits".to_owned(),
                        value: 1,
                    })
                    .map_err(|e| e.to_string())?;
                    ctx.emit(PendulumModCommand::GrantGold { amount: 25 })
                        .map_err(|e| e.to_string())?;
                    ctx.emit(PendulumModCommand::QueueSfx {
                        sfx_id: "sfx.attack".to_owned(),
                    })
                    .map_err(|e| e.to_string())
                }),
            ),
            (
                hook_turn.clone(),
                HookMeta {
                    layer: 2,
                    pack: pack_b.clone(),
                    handler_id: "b_veto".to_owned(),
                    phase: HookPhase::Before,
                    priority: 100,
                },
                PendulumHook::new(|ctx| ctx.cancel().map_err(|e| e.to_string())),
            ),
        ])
        .expect("install ordered hooks");

    let mut dmg_event = PendulumHookEvent::BattleDamage {
        attacker_id: "hero.traveler".to_owned(),
        target_id: "enemy.clockwork_beetle".to_owned(),
        damage: 15,
    };
    let outcome = runtime
        .dispatch_hook(&hook_damage, &mut dmg_event)
        .expect("dispatch damage hook");
    assert!(!outcome.canceled);
    assert!(outcome.replaced);
    assert_eq!(
        outcome.executed_handlers,
        vec!["a_observe", "a_before", "b_replace", "a_after"]
    );
    assert_eq!(
        dmg_event,
        PendulumHookEvent::BattleDamage {
            attacker_id: "hero.traveler".to_owned(),
            target_id: "enemy.clockwork_beetle".to_owned(),
            damage: 50, // (15 + 10) * 2
        }
    );

    // Veto test on `battle.turn`.
    let mut turn_event = PendulumHookEvent::BattleTurn {
        turn_counter: 1,
        actor_id: "hero.traveler".to_owned(),
    };
    let veto_outcome = runtime
        .dispatch_hook(&hook_turn, &mut turn_event)
        .expect("dispatch vetoed hook");
    assert!(veto_outcome.canceled);
    assert!(!veto_outcome.replaced);

    // 3. Capability & namespace enforcement on commands.
    assert!(matches!(
        runtime.push_command(
            1,
            &pack_a,
            PendulumModCommand::SetFlag {
                key: "mod_b:spoof".to_owned(),
                value: true,
            }
        ),
        Err(PushCommandError::Command(
            CommandError::ForeignNamespace { .. }
        ))
    ));
    assert!(matches!(
        runtime.push_command(
            2,
            &pack_b,
            PendulumModCommand::SetFlag {
                key: "mod_b:denied".to_owned(),
                value: true,
            }
        ),
        Err(PushCommandError::Command(CommandError::MissingCapability {
            ref capability,
            ..
        })) if capability == CAP_MOD_STATE_WRITE
    ));
    assert!(matches!(
        runtime.push_command(2, &pack_b, PendulumModCommand::GrantGold { amount: 99 }),
        Err(PushCommandError::Command(CommandError::MissingCapability {
            ref capability,
            ..
        })) if capability == CAP_SIM_ECONOMY
    ));

    // Commit pending authorized commands atomically to ModStateFile + WorldSim.
    let gold_before = sim.gold();
    let committed = runtime
        .commit_commands(Some(&mut sim))
        .expect("commit authorized commands");
    assert_eq!(committed.len(), 5);
    assert_eq!(sim.gold(), gold_before + 25);
    assert!(sim.queued_sfx().iter().any(|s| s == "sfx.attack"));
    assert_eq!(runtime.notices(), ["mod_b replaced damage"]);
    assert!(
        runtime
            .mod_state()
            .flag(&StateKey::parse("mod_a:struck").unwrap())
    );
    assert_eq!(
        runtime
            .mod_state()
            .var(&StateKey::parse("mod_a:hits").unwrap()),
        1
    );

    // 4. Replaceable subsystem providers: unordered conflict fails; `load_after` wins;
    //    unoverridden slot returns None (zero-overhead native Rust default).
    let dmg_slot = ProviderSlotId::new(PROVIDER_BATTLE_DAMAGE).unwrap();
    let prog_slot = ProviderSlotId::new(PROVIDER_PROGRESSION).unwrap();
    let prov_err = runtime
        .install_providers([
            (
                dmg_slot.clone(),
                ProviderSource {
                    layer: 1,
                    pack: pack_a.clone(),
                    provider_id: "a_dmg".to_owned(),
                },
                PendulumProvider::BattleDamage(Arc::new(|p, _| u32::from(p) * 4)),
            ),
            (
                dmg_slot.clone(),
                ProviderSource {
                    layer: 3,
                    pack: pack_c.clone(),
                    provider_id: "c_dmg".to_owned(),
                },
                PendulumProvider::BattleDamage(Arc::new(|p, _| u32::from(p) * 5)),
            ),
        ])
        .expect_err("unordered providers must conflict");
    assert!(matches!(
        prov_err[0],
        ProviderInstallError::Kit(ProviderError::UnorderedConflict(_))
    ));

    runtime
        .install_providers([
            (
                dmg_slot.clone(),
                ProviderSource {
                    layer: 1,
                    pack: pack_a,
                    provider_id: "a_dmg".to_owned(),
                },
                PendulumProvider::BattleDamage(Arc::new(|p, _| u32::from(p) * 4)),
            ),
            (
                dmg_slot.clone(),
                ProviderSource {
                    layer: 2,
                    pack: pack_b,
                    provider_id: "b_dmg".to_owned(),
                },
                PendulumProvider::BattleDamage(Arc::new(|p, d| u32::from(p) * 7 - u32::from(d))),
            ),
        ])
        .expect("ordered providers resolve cleanly");
    assert!(runtime.provider(&prog_slot).is_none());
    let winner = runtime
        .provider(&dmg_slot)
        .expect("winning damage provider");
    assert_eq!(winner.source.provider_id, "b_dmg");
    let PendulumProvider::BattleDamage(ref calc) = winner.provider else {
        panic!("expected BattleDamage provider");
    };
    assert_eq!(calc(10, 4), 66);

    // 5. Persistent ModStateFile pairs cleanly with kit-state two-file transactions.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let save_dir = std::env::temp_dir().join(format!("pendulum-p2-state-{nanos}"));
    fs::create_dir_all(&save_dir).expect("mkdir saves");
    let slot_paths = PairedSlotPaths::for_slot(&save_dir, "slot_1", "json").expect("paired paths");
    commit_paired(
        &slot_paths,
        b"{\"primary\":true}",
        Some(runtime.mod_state()),
        &StateLimits::default(),
    )
    .expect("commit paired save");
    let view = read_paired_readonly(&slot_paths, &StateLimits::default())
        .expect("read paired")
        .expect("slot exists");
    assert_eq!(view.sidecar.as_ref(), Some(runtime.mod_state()));
    let _ = fs::remove_dir_all(&save_dir);
}

#[test]
fn script_scheduler_runs_multi_tick_coroutines_with_authoritative_owner_isolation() {
    let pack_a = PackId::new("mod_a").unwrap();
    let pack_b = PackId::new("mod_b").unwrap();
    let order = PackOrderGraph::from_layers(
        vec![
            PackId::new("sandbox").unwrap(),
            pack_a.clone(),
            pack_b.clone(),
        ],
        &[(2, 1)],
    )
    .expect("order graph");

    let mut caps_a = kit_runtime::CapabilitySet::new();
    caps_a.insert(CAP_MOD_STATE_READ);
    caps_a.insert(CAP_MOD_STATE_WRITE);
    caps_a.insert(CAP_SIM_AUDIO);
    caps_a.insert(CAP_SIM_DIALOGUE);
    caps_a.insert(CAP_SIM_ECONOMY);

    let mut caps_b = kit_runtime::CapabilitySet::new();
    caps_b.insert(CAP_MOD_STATE_READ);
    caps_b.insert(CAP_SIM_DIALOGUE);

    let mut grants = BTreeMap::new();
    grants.insert(pack_a.clone(), caps_a);
    grants.insert(pack_b.clone(), caps_b);

    let mut runtime = PendulumModRuntime::from_order_and_grants(order, grants);
    runtime.set_budget(RuntimeBudget::default());

    // Coroutine A (`mod_a`): evaluates embedded kit-expr, writes own var, waits 2 frames,
    // waits on signal "quest_done", emits notice + SFX + gold, and returns cleanly.
    let double_expr = compile(
        "x * 2 + 5",
        &Signature::new(ValTy::Int).param("x", ValTy::Int),
        &HostRegistry::new(),
        &CompileLimits::default(),
    )
    .expect("compile expr");
    let prog_a = Arc::new(ScriptProgram::new(
        0,
        vec![double_expr],
        vec![
            Instr::Push(ScriptVal::Int(10)),
            Instr::EvalExpr {
                expr_index: 0,
                arg_count: 1,
            },
            Instr::WriteVar("mod_a:score".to_owned()),
            Instr::Yield(YieldKind::WaitFrames(2)),
            Instr::Yield(YieldKind::WaitSignal("quest_done".to_owned())),
            Instr::HostCall {
                op: PendulumScriptOp::EmitNotice,
                arity: 1,
                step_cost: 1,
            },
            Instr::Pop,
            Instr::Push(ScriptVal::str("sfx.victory")),
            Instr::HostCall {
                op: PendulumScriptOp::QueueSfx,
                arity: 1,
                step_cost: 1,
            },
            Instr::Pop,
            Instr::Push(ScriptVal::Int(42)),
            Instr::HostCall {
                op: PendulumScriptOp::GrantGold,
                arity: 1,
                step_cost: 1,
            },
            Instr::Pop,
            Instr::Halt,
        ],
    ));

    // Coroutine B (`mod_b`, lacks `mod_state.write`): attempts to write `mod_a:score`.
    let prog_b_no_cap = Arc::new(ScriptProgram::new(
        0,
        vec![],
        vec![
            Instr::Push(ScriptVal::Bool(true)),
            Instr::WriteFlag("mod_a:spoofed".to_owned()),
            Instr::Halt,
        ],
    ));

    // Coroutine C (`mod_a`, HAS `mod_state.write`): attempts to write foreign `mod_b:secret`.
    let prog_c_foreign = Arc::new(ScriptProgram::new(
        0,
        vec![],
        vec![
            Instr::Push(ScriptVal::Bool(true)),
            Instr::WriteFlag("mod_b:secret".to_owned()),
            Instr::Halt,
        ],
    ));

    let cid_a = runtime
        .spawn_coroutine(1, pack_a.clone(), prog_a)
        .expect("spawn A");
    let cid_b = runtime
        .spawn_coroutine(2, pack_b, prog_b_no_cap)
        .expect("spawn B");
    let cid_c = runtime
        .spawn_coroutine(1, pack_a, prog_c_foreign)
        .expect("spawn C");
    assert_eq!(runtime.active_coroutines(), 3);

    // Tick 1: B faults (missing capability), C faults (foreign namespace), A suspends on WaitFrames(2).
    let t1 = runtime.tick_coroutines(1, SchedulerBudget::default());
    assert!(t1.completed.is_empty());
    assert_eq!(t1.faulted.len(), 2);
    assert!(t1.faulted.iter().any(|(id, _, err)| {
        *id == cid_b
            && matches!(err, ScriptError::HostError { message, .. } if message.contains(CAP_MOD_STATE_WRITE))
    }));
    assert!(t1.faulted.iter().any(|(id, _, err)| {
        *id == cid_c
            && matches!(err, ScriptError::HostError { message, .. } if message.contains("foreign") || message.contains("mod_b"))
    }));
    assert_eq!(runtime.active_coroutines(), 1);

    // Tick 2: A still waiting 1 more frame before reaching WaitSignal.
    let t2 = runtime.tick_coroutines(2, SchedulerBudget::default());
    assert!(t2.completed.is_empty() && t2.faulted.is_empty());

    // Tick 3: A resumes from WaitFrames(2) and suspends on WaitSignal("quest_done").
    let t3 = runtime.tick_coroutines(3, SchedulerBudget::default());
    assert!(t3.completed.is_empty() && t3.faulted.is_empty());

    let sig = runtime.deliver_signal(
        "quest_done",
        &ScriptVal::str("Quest complete!"),
        ScriptBudget::default(),
    );
    assert_eq!(sig.woken, vec![cid_a]);
    assert!(sig.faulted.is_empty());

    // Tick 4: A completes cleanly and queues notice, SFX, and gold.
    let t4 = runtime.tick_coroutines(4, SchedulerBudget::default());
    assert!(t4.faulted.is_empty());
    assert_eq!(t4.completed.len(), 1);
    assert_eq!(t4.completed[0].0, cid_a);
    assert_eq!(runtime.active_coroutines(), 0);

    let db = ContentStack::mount([sandbox_dir()])
        .expect("mount sandbox")
        .load_database()
        .expect("load sandbox");
    let mut sim = WorldSim::new(db).expect("boot sim");
    let gold_before = sim.gold();
    runtime
        .commit_commands(Some(&mut sim))
        .expect("commit coroutine commands");

    assert_eq!(
        runtime
            .mod_state()
            .var(&StateKey::parse("mod_a:score").unwrap()),
        25
    );
    assert_eq!(runtime.notices(), ["Quest complete!"]);
    assert_eq!(sim.gold(), gold_before + 42);
    assert!(sim.queued_sfx().iter().any(|s| s == "sfx.victory"));
}
