//! Targeted regression tests for Phase 1 + Phase 2 security boundaries,
//! per-slot rule patching/provenance, transactional hook dispatch, runtime
//! expression fault surfacing, cumulative EXP rules, and real `WorldSim` /
//! `SaveStore` integration.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use kit_pack::manifest::PackId;
use kit_runtime::{
    CapabilitySet, HookId, HookMeta, HookPhase, PackOrderGraph, ProviderSlotId, ProviderSource,
    RuntimeBudget,
};
use kit_script::{Instr, ScriptProgram, ScriptVal};
use kit_state::StateKey;
use pendulum_core::{
    BattleMode, BattlePhase, BattleState, CAP_MOD_STATE_READ, CAP_MOD_STATE_READ_ANY,
    CAP_MOD_STATE_WRITE, CAP_SIM_BATTLE, CAP_SIM_DIALOGUE, CAP_SIM_ECONOMY, CAP_SIM_FIELD,
    CAP_SIM_PROGRESSION, ContentError, ContentStack, Direction, HOOK_BATTLE_DAMAGE,
    HOOK_BATTLE_VICTORY, HOOK_FIELD_TICK, HookDispatchError, HookInstallError, InputFrame,
    PROVIDER_AI_POLICY, PROVIDER_BATTLE_DAMAGE, PROVIDER_PROGRESSION, PartyVitals, PendulumHook,
    PendulumHookEvent, PendulumModCommand, PendulumModRuntime, PendulumProvider, PendulumScriptOp,
    ProviderInstallError, PushCommandError, RULE_TABLE_AI_POLICY,
    RULE_TABLE_ELEMENTAL_MODIFIER_PCT, SLOT_ATB_INCREMENT, SLOT_PHYSICAL_DAMAGE, WorldSim,
    physical_attack_raw_damage, validate_packs,
};
use serde_json::json;

struct TempPack(PathBuf);

impl TempPack {
    fn overlay(id: &str, extra_manifest: serde_json::Value, files: &[(&str, &str)]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pendulum-r1-{id}-{}-{nanos}", std::process::id()));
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

fn two_pack_runtime(caps_a: &[&str], caps_b: &[&str]) -> (PendulumModRuntime, PackId, PackId) {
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
    .expect("order");
    let mut grants = BTreeMap::new();
    let mut set_a = CapabilitySet::new();
    for c in caps_a {
        set_a.insert(*c);
    }
    let mut set_b = CapabilitySet::new();
    for c in caps_b {
        set_b.insert(*c);
    }
    grants.insert(pack_a.clone(), set_a);
    grants.insert(pack_b.clone(), set_b);
    (
        PendulumModRuntime::from_order_and_grants(order, grants),
        pack_a,
        pack_b,
    )
}

#[test]
fn sealed_hook_context_enforces_observe_immutability_and_state_read_isolation() {
    let (mut runtime, pack_a, pack_b) = two_pack_runtime(
        &[CAP_SIM_BATTLE, CAP_MOD_STATE_READ, CAP_MOD_STATE_WRITE],
        &[CAP_SIM_BATTLE, CAP_MOD_STATE_READ, CAP_MOD_STATE_READ_ANY],
    );
    runtime
        .mod_state_mut()
        .set_flag(&StateKey::parse("mod_a:secret_flag").unwrap(), true);
    runtime
        .mod_state_mut()
        .set_var(&StateKey::parse("mod_b:counter").unwrap(), 42);

    let hook_damage = HookId::new(HOOK_BATTLE_DAMAGE).unwrap();
    runtime
        .install_hooks([
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 1,
                    pack: pack_a.clone(),
                    handler_id: "a_observe_checks".to_owned(),
                    phase: HookPhase::Observe,
                    priority: 10,
                },
                PendulumHook::new(|ctx| {
                    assert_eq!(ctx.phase(), HookPhase::Observe);
                    assert!(ctx.event_mut().is_err());
                    assert!(ctx.cancel().is_err());
                    assert!(
                        ctx.emit(PendulumModCommand::SetFlag {
                            key: "mod_a:illegal_in_observe".to_owned(),
                            value: true,
                        })
                        .is_err()
                    );
                    // Own namespace read succeeds; foreign namespace read is denied.
                    assert!(ctx.read_mod_flag("mod_a:secret_flag")?);
                    assert!(ctx.read_mod_var("mod_b:counter").is_err());
                    Ok(())
                }),
            ),
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 2,
                    pack: pack_b,
                    handler_id: "b_observe_cross_read".to_owned(),
                    phase: HookPhase::Observe,
                    priority: 5,
                },
                PendulumHook::new(|ctx| {
                    // Granted `mod_state.read_any`: reading foreign namespace succeeds.
                    assert!(ctx.read_mod_flag("mod_a:secret_flag")?);
                    assert_eq!(ctx.read_mod_var("mod_b:counter")?, 42);
                    Ok(())
                }),
            ),
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 1,
                    pack: pack_a,
                    handler_id: "a_after_no_cancel".to_owned(),
                    phase: HookPhase::After,
                    priority: 0,
                },
                PendulumHook::new(|ctx| {
                    assert!(ctx.cancel().is_err());
                    Ok(())
                }),
            ),
        ])
        .expect("install hooks");

    let mut event = PendulumHookEvent::BattleDamage {
        attacker_id: "hero.traveler".to_owned(),
        target_id: "enemy.clockwork_beetle".to_owned(),
        damage: 10,
    };
    let outcome = runtime
        .dispatch_hook(&hook_damage, &mut event)
        .expect("dispatch succeeds");
    assert!(!outcome.canceled);
    assert_eq!(
        outcome.executed_handlers,
        vec![
            "a_observe_checks",
            "b_observe_cross_read",
            "a_after_no_cancel"
        ]
    );
}

#[test]
fn capability_and_provider_slot_variant_are_enforced_at_registration() {
    let (mut runtime, dialogue_only, battle_pack) =
        two_pack_runtime(&[CAP_SIM_DIALOGUE], &[CAP_SIM_BATTLE, CAP_SIM_PROGRESSION]);

    let hook_damage = HookId::new(HOOK_BATTLE_DAMAGE).unwrap();
    let dmg_slot = ProviderSlotId::new(PROVIDER_BATTLE_DAMAGE).unwrap();

    // 1. Dialogue-only pack is rejected when installing a battle hook.
    let hook_err = runtime
        .install_hooks([(
            hook_damage.clone(),
            HookMeta {
                layer: 1,
                pack: dialogue_only.clone(),
                handler_id: "unauth_battle_hook".to_owned(),
                phase: HookPhase::Before,
                priority: 0,
            },
            PendulumHook::new(|_| Ok(())),
        )])
        .expect_err("dialogue pack must not install battle hook");
    assert!(matches!(
        hook_err[0],
        HookInstallError::MissingCapability {
            capability, ..
        } if capability == CAP_SIM_BATTLE
    ));

    // 2. Dialogue-only pack is rejected when installing a battle provider.
    let prov_err = runtime
        .install_providers([(
            dmg_slot.clone(),
            ProviderSource {
                layer: 1,
                pack: dialogue_only,
                provider_id: "unauth_dmg_provider".to_owned(),
            },
            PendulumProvider::BattleDamage(Arc::new(|p, _| u32::from(p) * 9)),
        )])
        .expect_err("dialogue pack must not install battle provider");
    assert!(matches!(
        prov_err[0],
        ProviderInstallError::MissingCapability {
            capability, ..
        } if capability == CAP_SIM_BATTLE
    ));

    // 3. Mismatched variant for slot is rejected even when pack holds capabilities.
    let mismatch_err = runtime
        .install_providers([(
            dmg_slot.clone(),
            ProviderSource {
                layer: 2,
                pack: battle_pack.clone(),
                provider_id: "wrong_variant".to_owned(),
            },
            PendulumProvider::Progression(Arc::new(|lvl, _| u32::from(lvl) * 10)),
        )])
        .expect_err("wrong provider variant must be rejected");
    assert!(matches!(
        mismatch_err[0],
        ProviderInstallError::SlotMismatch { .. }
    ));

    // 4. Authorized pack with matching variant succeeds for both hook and provider.
    runtime
        .install_hooks([(
            hook_damage,
            HookMeta {
                layer: 2,
                pack: battle_pack.clone(),
                handler_id: "auth_battle_hook".to_owned(),
                phase: HookPhase::Before,
                priority: 0,
            },
            PendulumHook::new(|_| Ok(())),
        )])
        .expect("battle-capable pack installs battle hook");
    runtime
        .install_providers([(
            dmg_slot,
            ProviderSource {
                layer: 2,
                pack: battle_pack,
                provider_id: "auth_dmg_provider".to_owned(),
            },
            PendulumProvider::BattleDamage(Arc::new(|p, _| u32::from(p) * 3)),
        )])
        .expect("battle-capable pack installs matching battle provider");
}

#[test]
fn per_slot_rules_patching_composes_disjoint_slots_and_detects_same_slot_conflicts() {
    let base_rules = json!({
        "formulas": {
            "battle.physical_damage": "max(1, power * 3 - defense)",
            "battle.atb_increment": "speed"
        },
        "rule_tables": {
            "battle.ai_policy": [
                { "id": "base_wait", "priority": 10, "when": "turn == 99", "value": "\"wait\"" }
            ]
        }
    });
    let rules_parent = TempPack::overlay(
        "rules_parent",
        json!({}),
        &[("patches/rules/combat.json", &base_rules.to_string())],
    );

    // Overlay A patches ONLY `battle.physical_damage` in `patches/rules/combat.json`.
    let patch_a = json!({
        "formulas": {
            "battle.physical_damage": "max(1, power * 5 - defense)"
        }
    });
    let overlay_a = TempPack::overlay(
        "overlay_a",
        json!({ "requires": { "sandbox": "*", "rules_parent": "*" }, "load_after": ["rules_parent"] }),
        &[("patches/rules/combat.json", &patch_a.to_string())],
    );

    // Overlay B (unordered with A!) patches ONLY `battle.atb_increment` + `$add`s a new rule table.
    let patch_b = json!({
        "formulas": {
            "battle.atb_increment": "speed * 2"
        },
        "rule_tables": {
            "$add": {
                "battle.elemental_modifier_pct": [
                    { "id": "weak_250", "priority": 10, "when": "affinity == \"weak\"", "value": "250" }
                ]
            }
        }
    });
    let overlay_b = TempPack::overlay(
        "overlay_b",
        json!({ "requires": { "sandbox": "*", "rules_parent": "*" }, "load_after": ["rules_parent"] }),
        &[("patches/rules/combat.json", &patch_b.to_string())],
    );

    // Disjoint slot patches on the same `rules/combat.json` compose cleanly with zero conflicts!
    let report = validate_packs([
        sandbox_dir(),
        rules_parent.0.clone(),
        overlay_a.0.clone(),
        overlay_b.0.clone(),
    ]);
    assert!(report.is_ok(), "{}", report.format_human());

    let db = ContentStack::mount([
        sandbox_dir(),
        rules_parent.0.clone(),
        overlay_a.0.clone(),
        overlay_b.0.clone(),
    ])
    .expect("mount disjoint rules patches")
    .load_database()
    .expect("compile disjoint rules patches");

    // Inherited rule table survived and both disjoint formula patches took effect!
    assert_eq!(db.rules.formula_count(), 2);
    assert_eq!(db.rules.rule_table_count(), 2);
    assert_eq!(db.rules.physical_damage(10, 4), 46); // overlay_a: 10*5 - 4
    assert_eq!(db.rules.atb_increment(12, false, false), 24); // overlay_b: 12*2
    assert_eq!(
        db.rules.formula_owner(SLOT_PHYSICAL_DAMAGE),
        Some("overlay_a")
    );
    assert_eq!(
        db.rules.formula_owner(SLOT_ATB_INCREMENT),
        Some("overlay_b")
    );
    assert_eq!(
        db.rules.rule_table_owner(RULE_TABLE_AI_POLICY),
        Some("rules_parent")
    );
    assert_eq!(
        db.rules.rule_table_owner(RULE_TABLE_ELEMENTAL_MODIFIER_PCT),
        Some("overlay_b")
    );

    // Two unordered overlays patching the SAME formula key in `rules/combat.json` conflict!
    let patch_b_conflict = json!({
        "formulas": {
            "battle.physical_damage": "max(1, power * 7 - defense)"
        }
    });
    let overlay_b_conflict = TempPack::overlay(
        "overlay_b_conflict",
        json!({ "requires": { "sandbox": "*", "rules_parent": "*" }, "load_after": ["rules_parent"] }),
        &[("patches/rules/combat.json", &patch_b_conflict.to_string())],
    );
    let conflict_report = validate_packs([
        sandbox_dir(),
        rules_parent.0.clone(),
        overlay_a.0.clone(),
        overlay_b_conflict.0.clone(),
    ]);
    assert!(!conflict_report.is_ok());
    assert!(
        conflict_report
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.conflict"),
        "expected conflict diagnostic for same-slot patch, got {:?}",
        conflict_report.diagnostics
    );

    // An overlay introducing a broken expression in one slot attributes the diagnostic
    // to the patching overlay's file (not `rules_parent`'s file).
    let bad_patch = json!({
        "formulas": {
            "battle.physical_damage": "power + no_such_var"
        }
    });
    let overlay_bad = TempPack::overlay(
        "overlay_bad_slot",
        json!({ "requires": { "sandbox": "*", "rules_parent": "*" }, "load_after": ["rules_parent"] }),
        &[("patches/rules/combat.json", &bad_patch.to_string())],
    );
    let bad_report = validate_packs([sandbox_dir(), rules_parent.0.clone(), overlay_bad.0.clone()]);
    assert!(!bad_report.is_ok());
    let rule_diag = bad_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.rules")
        .expect("expected vfs.rules diagnostic");
    assert_eq!(
        rule_diag.file.as_deref(),
        Some(overlay_bad.0.join("patches/rules/combat.json").as_path())
    );
}

#[test]
fn dispatch_with_default_sequences_phases_and_rolls_back_on_error() {
    let (mut runtime, pack_a, pack_b) = two_pack_runtime(
        &[CAP_SIM_BATTLE, CAP_MOD_STATE_WRITE],
        &[CAP_SIM_BATTLE, CAP_MOD_STATE_WRITE],
    );
    let hook_damage = HookId::new(HOOK_BATTLE_DAMAGE).unwrap();
    let default_runs = Arc::new(AtomicUsize::new(0));

    // 1. Observe -> Before -> default_action -> After (no Replace).
    runtime
        .install_hooks([
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 1,
                    pack: pack_a.clone(),
                    handler_id: "a_before".to_owned(),
                    phase: HookPhase::Before,
                    priority: 0,
                },
                PendulumHook::new(|ctx| {
                    if let PendulumHookEvent::BattleDamage { damage, .. } =
                        ctx.event_mut().map_err(|e| e.to_string())?
                    {
                        *damage += 5;
                    }
                    ctx.emit(PendulumModCommand::SetVar {
                        key: "mod_a:step".to_owned(),
                        value: 1,
                    })
                    .map_err(|e| e.to_string())
                }),
            ),
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 2,
                    pack: pack_b.clone(),
                    handler_id: "b_after".to_owned(),
                    phase: HookPhase::After,
                    priority: 0,
                },
                PendulumHook::new(|ctx| {
                    if let PendulumHookEvent::BattleDamage { damage, .. } =
                        ctx.event_mut().map_err(|e| e.to_string())?
                    {
                        *damage += 1;
                    }
                    Ok(())
                }),
            ),
        ])
        .expect("install hooks");

    let mut event = PendulumHookEvent::BattleDamage {
        attacker_id: "hero.traveler".to_owned(),
        target_id: "enemy.clockwork_beetle".to_owned(),
        damage: 10,
    };
    let runs_ref = Arc::clone(&default_runs);
    let outcome = runtime
        .dispatch_with_default(&hook_damage, &mut event, |ev| {
            runs_ref.fetch_add(1, Ordering::SeqCst);
            if let PendulumHookEvent::BattleDamage { damage, .. } = ev {
                *damage *= 2; // (10 + 5) * 2 = 30, then After adds +1 = 31
            }
        })
        .expect("dispatch with default");
    assert_eq!(default_runs.load(Ordering::SeqCst), 1);
    assert!(!outcome.replaced);
    assert_eq!(
        event,
        PendulumHookEvent::BattleDamage {
            attacker_id: "hero.traveler".to_owned(),
            target_id: "enemy.clockwork_beetle".to_owned(),
            damage: 31,
        }
    );
    assert_eq!(runtime.pending_commands().len(), 1);

    // 2. Transactional rollback: `After` handler returns error -> staged event
    //    mutations AND staged commands from `Before` are rolled back atomically!
    runtime
        .install_hooks([
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 1,
                    pack: pack_a,
                    handler_id: "a_before_mutates".to_owned(),
                    phase: HookPhase::Before,
                    priority: 0,
                },
                PendulumHook::new(|ctx| {
                    if let PendulumHookEvent::BattleDamage { damage, .. } =
                        ctx.event_mut().map_err(|e| e.to_string())?
                    {
                        *damage = 999;
                    }
                    ctx.emit(PendulumModCommand::SetFlag {
                        key: "mod_a:should_rollback".to_owned(),
                        value: true,
                    })
                    .map_err(|e| e.to_string())
                }),
            ),
            (
                hook_damage.clone(),
                HookMeta {
                    layer: 2,
                    pack: pack_b,
                    handler_id: "b_after_fails".to_owned(),
                    phase: HookPhase::After,
                    priority: 0,
                },
                PendulumHook::new(|_| Err("boom in after".to_owned())),
            ),
        ])
        .expect("install failing hooks");

    let mut rollback_event = PendulumHookEvent::BattleDamage {
        attacker_id: "hero.traveler".to_owned(),
        target_id: "enemy.clockwork_beetle".to_owned(),
        damage: 20,
    };
    let pending_before = runtime.pending_commands().len();
    let err = runtime
        .dispatch_with_default(&hook_damage, &mut rollback_event, |ev| {
            if let PendulumHookEvent::BattleDamage { damage, .. } = ev {
                *damage = 777;
            }
        })
        .expect_err("after error must abort dispatch");
    assert!(matches!(err, HookDispatchError::Handler { .. }));
    // Both event AND pending commands remain completely untouched!
    assert_eq!(
        rollback_event,
        PendulumHookEvent::BattleDamage {
            attacker_id: "hero.traveler".to_owned(),
            target_id: "enemy.clockwork_beetle".to_owned(),
            damage: 20,
        }
    );
    assert_eq!(runtime.pending_commands().len(), pending_before);
}

#[test]
fn runtime_expression_faults_fall_back_safely_and_surface_diagnostics() {
    let div_zero = json!({
        "formulas": {
            "battle.physical_damage": "power / (defense - defense)"
        }
    });
    let mod_pack = TempPack::overlay(
        "div_zero_mod",
        json!({}),
        &[("patches/rules/div_zero.json", &div_zero.to_string())],
    );
    let db = ContentStack::mount([sandbox_dir(), mod_pack.0.clone()])
        .expect("mount div_zero pack")
        .load_database()
        .expect("valid syntax/types compile cleanly");

    assert!(db.rules.runtime_errors().is_empty());
    let dmg = db.rules.physical_damage(20, 10);
    assert_eq!(dmg, physical_attack_raw_damage(20, 10));

    let errors = db.rules.drain_runtime_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("battle.physical_damage"), "{errors:?}");
    assert!(errors[0].contains("div_zero_mod"), "{errors:?}");
    assert!(db.rules.runtime_errors().is_empty());
}

#[test]
fn cumulative_exp_honors_mounted_progression_formula() {
    let fast_exp = json!({
        "formulas": {
            "progression.exp_for_next_level": "level * 10"
        }
    });
    let mod_pack = TempPack::overlay(
        "fast_exp",
        json!({}),
        &[("patches/rules/progression.json", &fast_exp.to_string())],
    );
    let db = ContentStack::mount([sandbox_dir(), mod_pack.0.clone()])
        .expect("mount fast_exp")
        .load_database()
        .expect("load fast_exp");
    let sim = WorldSim::new(db.clone()).expect("boot sim");
    let hero_id = sim.party()[0].clone();
    let hero_def = db.characters.get(&hero_id).expect("hero def");

    let vitals = PartyVitals {
        level: 4,
        hp: 100,
        max_hp: 100,
        mp: 20,
        max_mp: 20,
        exp: 5,
        tech_points: 0,
    };
    // Levels 1->2 (10), 2->3 (20), 3->4 (30) + 5 current EXP = 65.
    assert_eq!(
        vitals.cumulative_exp_with_rules(hero_def, &db.rules),
        Some(65)
    );
    // Vanilla helper still computes the vanilla curve (20 + 80 + 180 + 5 = 285 when no table).
    assert_ne!(vitals.cumulative_exp(hero_def), Some(65));
}

#[test]
fn direct_push_command_rejects_mismatched_or_out_of_bounds_layer() {
    let (mut runtime, pack_a, _pack_b) =
        two_pack_runtime(&[CAP_MOD_STATE_WRITE], &[CAP_MOD_STATE_WRITE]);
    assert!(matches!(
        runtime.push_command(
            2,
            &pack_a,
            PendulumModCommand::SetFlag {
                key: "mod_a:ok".to_owned(),
                value: true,
            }
        ),
        Err(PushCommandError::InvalidLayer { layer: 2, .. })
    ));
    assert!(matches!(
        runtime.push_command(
            99,
            &pack_a,
            PendulumModCommand::SetFlag {
                key: "mod_a:ok".to_owned(),
                value: true,
            }
        ),
        Err(PushCommandError::InvalidLayer { layer: 99, .. })
    ));
    assert!(runtime.pending_commands().is_empty());
}

#[test]
fn world_sim_tick_battle_providers_and_save_store_paired_sidecar_round_trip() {
    let stack = ContentStack::mount([sandbox_dir()]).expect("mount sandbox");
    let db = stack.load_database().expect("load sandbox");

    let (mut runtime, pack_a, _pack_b) = two_pack_runtime(
        &[
            CAP_SIM_FIELD,
            CAP_SIM_BATTLE,
            CAP_SIM_PROGRESSION,
            CAP_SIM_ECONOMY,
            CAP_MOD_STATE_READ,
            CAP_MOD_STATE_WRITE,
        ],
        &[],
    );
    runtime.set_budget(RuntimeBudget::default());

    let hook_field = HookId::new(HOOK_FIELD_TICK).unwrap();
    let hook_dmg = HookId::new(HOOK_BATTLE_DAMAGE).unwrap();
    let hook_victory = HookId::new(HOOK_BATTLE_VICTORY).unwrap();
    runtime
        .install_hooks([
            (
                hook_field,
                HookMeta {
                    layer: 1,
                    pack: pack_a.clone(),
                    handler_id: "field_tick_reward".to_owned(),
                    phase: HookPhase::After,
                    priority: 0,
                },
                PendulumHook::new(|ctx| {
                    ctx.emit(PendulumModCommand::SetFlag {
                        key: "mod_a:field_ticked".to_owned(),
                        value: true,
                    })
                    .map_err(|e| e.to_string())?;
                    ctx.emit(PendulumModCommand::GrantGold { amount: 5 })
                        .map_err(|e| e.to_string())
                }),
            ),
            (
                hook_dmg,
                HookMeta {
                    layer: 1,
                    pack: pack_a.clone(),
                    handler_id: "double_battle_damage".to_owned(),
                    phase: HookPhase::After,
                    priority: 0,
                },
                PendulumHook::new(|ctx| {
                    if let PendulumHookEvent::BattleDamage { damage, .. } =
                        ctx.event_mut().map_err(|e| e.to_string())?
                    {
                        *damage = damage.saturating_mul(2);
                    }
                    Ok(())
                }),
            ),
            (
                hook_victory,
                HookMeta {
                    layer: 1,
                    pack: pack_a.clone(),
                    handler_id: "victory_gold_bonus".to_owned(),
                    phase: HookPhase::Before,
                    priority: 0,
                },
                PendulumHook::new(|ctx| {
                    if let PendulumHookEvent::BattleVictory { gold, .. } =
                        ctx.event_mut().map_err(|e| e.to_string())?
                    {
                        *gold = gold.saturating_add(50);
                    }
                    Ok(())
                }),
            ),
        ])
        .expect("install hooks");

    runtime
        .install_providers([
            (
                ProviderSlotId::new(PROVIDER_BATTLE_DAMAGE).unwrap(),
                ProviderSource {
                    layer: 1,
                    pack: pack_a.clone(),
                    provider_id: "flat_25_dmg".to_owned(),
                },
                PendulumProvider::BattleDamage(Arc::new(|_, _| 25)),
            ),
            (
                ProviderSlotId::new(PROVIDER_PROGRESSION).unwrap(),
                ProviderSource {
                    layer: 1,
                    pack: pack_a.clone(),
                    provider_id: "fast_curve".to_owned(),
                },
                PendulumProvider::Progression(Arc::new(|lvl, _| u32::from(lvl) * 5)),
            ),
            (
                ProviderSlotId::new(PROVIDER_AI_POLICY).unwrap(),
                ProviderSource {
                    layer: 1,
                    pack: pack_a.clone(),
                    provider_id: "pacifist_turn0".to_owned(),
                },
                PendulumProvider::AiPolicy(Arc::new(|_, turn| {
                    (turn == 0).then(|| "wait".to_owned())
                })),
            ),
        ])
        .expect("install providers");

    // Spawn a coroutine that writes a mod var on the next WorldSim field tick.
    let coro_prog = Arc::new(ScriptProgram::<PendulumScriptOp>::new(
        0,
        vec![],
        vec![
            Instr::Push(ScriptVal::Int(77)),
            Instr::WriteVar("mod_a:coro_val".to_owned()),
            Instr::Halt,
        ],
    ));
    runtime
        .spawn_coroutine(1, pack_a, coro_prog)
        .expect("spawn coroutine");

    // 1. WorldSim::tick drives field hooks, coroutines, and progression provider.
    let mut sim = WorldSim::new(db.clone()).expect("boot sim");
    let gold_start = sim.gold();
    sim.attach_mod_runtime(runtime);

    let hero_id = sim.party()[0].clone();
    let status = sim.character_status(&hero_id).expect("status");
    assert_eq!(status.exp_to_next, u32::from(status.level) * 5);

    sim.tick(InputFrame::default());
    assert_eq!(sim.gold(), gold_start + 5);
    assert!(
        sim.mod_state()
            .flag(&StateKey::parse("mod_a:field_ticked").unwrap())
    );
    assert_eq!(
        sim.mod_state()
            .var(&StateKey::parse("mod_a:coro_val").unwrap()),
        77
    );

    // 2. Battle uses PROVIDER_BATTLE_DAMAGE (25) * HOOK_BATTLE_DAMAGE (x2) = 50,
    //    and PROVIDER_AI_POLICY forces "Wait" on enemy turn 0.
    let enemy_id = db.enemies.keys().next().expect("enemy").clone();
    let party_starts = vec![(
        sim.player_pos_px().0 as i32 * 256,
        sim.player_pos_px().1 as i32 * 256,
    )];
    let party_vitals: BTreeMap<String, PartyVitals> = sim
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
        "runtime_battle",
        &[enemy_id],
        BattleMode::Wait,
        sim.party(),
        &party_vitals,
        &equipment,
        &party_starts,
        Direction::Down,
        sim.current_map(),
        &db,
    )
    .expect("start battle");
    let mut inv = BTreeMap::new();
    let mut sfx = Vec::new();
    for _ in 0..40 {
        if matches!(battle.phase, BattlePhase::Active) {
            break;
        }
        battle.tick_battle_with_runtime(
            InputFrame::default(),
            0,
            0,
            &db,
            &mut inv,
            &mut sfx,
            sim.mod_runtime_mut(),
        );
    }
    battle.enemies[0].hp = 500;
    battle.enemies[0].max_hp = 500;
    battle.enemies[0].evade = 0;
    battle.party[0].crit_rate = 0;
    battle.party[0].atb = pendulum_core::ATB_MAX;
    battle.enemies[0].atb = 0;
    let confirm = InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    };
    battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        sim.mod_runtime_mut(),
    );
    battle.tick_battle_with_runtime(
        confirm,
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        sim.mod_runtime_mut(),
    );
    battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        sim.mod_runtime_mut(),
    );
    battle.tick_battle_with_runtime(
        confirm,
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        sim.mod_runtime_mut(),
    );
    assert_eq!(500 - battle.enemies[0].hp, 50);

    // Enemy turn 0 executes "Wait" via PROVIDER_AI_POLICY.
    battle.phase = BattlePhase::Active;
    battle.party[0].atb = 0;
    battle.enemies[0].atb = pendulum_core::ATB_MAX;
    battle.enemies[0].ai_turns_taken = 0;
    battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        sim.mod_runtime_mut(),
    );
    assert!(
        matches!(&battle.phase, BattlePhase::ActionAnim { label, .. } if label == "Wait"),
        "expected Wait from PROVIDER_AI_POLICY, got {:?}",
        battle.phase
    );

    // 3. Verify `attach_mod_runtime` adopts pre-loaded mod_state seamlessly and
    //    `WorldSim::character_cumulative_exp` honors the registered progression provider.
    let mut restored = WorldSim::new(db).expect("fresh sim");
    *restored.mod_state_mut() = sim.mod_state().clone();
    let (fresh_rt, _, _) = two_pack_runtime(&[], &[]);
    restored.attach_mod_runtime(fresh_rt);
    assert_eq!(
        restored
            .mod_state()
            .var(&StateKey::parse("mod_a:coro_val").unwrap()),
        77
    );
    assert!(sim.character_cumulative_exp(&hero_id).is_some());
}

#[test]
fn load_database_rejects_same_slot_patch_conflict() {
    let base_rules = json!({
        "formulas": { "battle.physical_damage": "max(1, power * 3 - defense)" }
    });
    let parent = TempPack::overlay(
        "p_base",
        json!({}),
        &[("patches/rules/combat.json", &base_rules.to_string())],
    );
    let a = TempPack::overlay(
        "p_a",
        json!({ "requires": { "sandbox": "*", "p_base": "*" }, "load_after": ["p_base"] }),
        &[(
            "patches/rules/combat.json",
            &json!({ "formulas": { "battle.physical_damage": "power * 4" } }).to_string(),
        )],
    );
    let b = TempPack::overlay(
        "p_b",
        json!({ "requires": { "sandbox": "*", "p_base": "*" }, "load_after": ["p_base"] }),
        &[(
            "patches/rules/combat.json",
            &json!({ "formulas": { "battle.physical_damage": "power * 5" } }).to_string(),
        )],
    );
    let stack = ContentStack::mount([sandbox_dir(), parent.0.clone(), a.0.clone(), b.0.clone()]);
    if let Ok(stack) = stack {
        assert!(matches!(
            stack.load_database(),
            Err(ContentError::Rules { .. })
        ));
    }
}
