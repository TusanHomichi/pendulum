//! Regression tests for Round 2 Phase 2 lifecycle, hot reload, battle hook
//! completeness, victory/start cancellation, runtime cloning, and `StateLimits`
//! commit enforcement.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use kit_pack::manifest::PackId;
use kit_runtime::{
    CapabilitySet, HookId, HookMeta, HookPhase, PackOrderGraph, ProviderSlotId, ProviderSource,
};
use kit_script::{Instr, SchedulerBudget, ScriptProgram, ScriptVal, YieldKind};
use kit_state::{StateError, StateKey, StateLimits};
use pendulum_core::{
    ATB_MAX, BattleMode, BattlePhase, BattleState, BattleTickOutcome, CAP_MOD_STATE_READ,
    CAP_MOD_STATE_WRITE, CAP_SIM_BATTLE, CAP_SIM_ECONOMY, CAP_SIM_FIELD, ContentStack, Direction,
    HOOK_BATTLE_DAMAGE, HOOK_BATTLE_START, HOOK_BATTLE_TURN, HOOK_BATTLE_VICTORY, HOOK_MAP_ENTER,
    InputFrame, PROVIDER_BATTLE_DAMAGE, PendulumHook, PendulumHookEvent, PendulumModCommand,
    PendulumModRuntime, PendulumProvider, PendulumScriptOp, RuntimeCloneError, SaveStore, WorldSim,
};
use pendulum_schema::StatusEffect;

fn sandbox_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox")
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "pendulum-r2-{label}-{}-{nanos}",
        std::process::id()
    ))
}

fn runtime_for_pack_a(caps: &[&str]) -> (PendulumModRuntime, PackId) {
    let pack_a = PackId::new("mod_a").unwrap();
    let order =
        PackOrderGraph::from_layers(vec![PackId::new("sandbox").unwrap(), pack_a.clone()], &[])
            .expect("order");
    let mut set = CapabilitySet::new();
    for c in caps {
        set.insert(*c);
    }
    let mut grants = BTreeMap::new();
    grants.insert(pack_a.clone(), set);
    (
        PendulumModRuntime::from_order_and_grants(order, grants),
        pack_a,
    )
}

fn start_active_battle(sim: &WorldSim, db: &pendulum_core::GameDatabase) -> BattleState {
    let enemy_id = db.enemies.keys().next().expect("enemy").clone();
    let party_starts = vec![(
        sim.player_pos_px().0 as i32 * 256,
        sim.player_pos_px().1 as i32 * 256,
    )];
    let party_vitals: BTreeMap<_, _> = sim
        .party()
        .iter()
        .filter_map(|id| sim.party_vitals(id).map(|v| (id.clone(), v.clone())))
        .collect();
    let equipment: BTreeMap<_, _> = sim
        .party()
        .iter()
        .map(|id| (id.clone(), sim.equipment(id)))
        .collect();
    let mut battle = BattleState::start(
        "r2_battle",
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
    let mut inv = BTreeMap::new();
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
fn load_slot_and_new_game_plus_reset_transient_coroutines_and_pending_commands() {
    let db = ContentStack::mount([sandbox_dir()])
        .expect("mount sandbox")
        .load_database()
        .expect("load db");
    let dir = temp_dir("reset-transient");
    let store = SaveStore::new(&dir);

    // Save slot 1 cleanly as a cleared save (for NG+ test too).
    let slot_sim = WorldSim::new(db.clone()).expect("boot slot sim");
    let mut cleared = slot_sim.portable_save_data();
    cleared.clear_count = 1;
    store
        .save_data_to_slot(1, &cleared)
        .expect("save cleared slot 1");

    // Active sim has a delayed coroutine AND an uncommitted GrantGold command.
    let mut sim = WorldSim::new(db).expect("boot active sim");
    let (mut runtime, pack_a) = runtime_for_pack_a(&[
        CAP_MOD_STATE_READ,
        CAP_MOD_STATE_WRITE,
        CAP_SIM_ECONOMY,
        CAP_SIM_FIELD,
    ]);
    let delayed_prog = Arc::new(ScriptProgram::<PendulumScriptOp>::new(
        0,
        vec![],
        vec![
            Instr::Yield(YieldKind::WaitFrames(1)),
            Instr::Push(ScriptVal::Int(999)),
            Instr::WriteVar("mod_a:leaked".to_owned()),
            Instr::Halt,
        ],
    ));
    runtime
        .spawn_coroutine(1, pack_a.clone(), Arc::clone(&delayed_prog))
        .expect("spawn delayed");
    runtime
        .push_command(1, &pack_a, PendulumModCommand::GrantGold { amount: 500 })
        .expect("push pending gold");
    sim.attach_mod_runtime(runtime);
    assert_eq!(sim.mod_runtime().unwrap().active_coroutines(), 1);
    assert_eq!(sim.mod_runtime().unwrap().pending_commands().len(), 1);

    // Loading slot 1 must reset transient coroutines and pending commands.
    store.load_slot(1, &mut sim).expect("load slot 1");
    assert_eq!(sim.mod_runtime().unwrap().active_coroutines(), 0);
    assert!(sim.mod_runtime().unwrap().pending_commands().is_empty());
    let gold_after_load = sim.gold();
    for _ in 0..5 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.gold(), gold_after_load);
    assert_eq!(
        sim.mod_state()
            .var(&StateKey::parse("mod_a:leaked").unwrap()),
        0
    );

    // Same guarantee for `load_slot_new_game_plus` (plus persistent mod_state cleared).
    sim.mod_state_mut()
        .set_flag(&StateKey::parse("mod_a:old_run").unwrap(), true);
    sim.mod_runtime_mut()
        .unwrap()
        .spawn_coroutine(1, pack_a.clone(), delayed_prog)
        .expect("spawn delayed for ng+");
    sim.mod_runtime_mut()
        .unwrap()
        .push_command(1, &pack_a, PendulumModCommand::GrantGold { amount: 250 })
        .expect("push pending gold for ng+");
    store
        .load_slot_new_game_plus(1, &mut sim)
        .expect("load slot 1 NG+");
    assert_eq!(sim.mod_runtime().unwrap().active_coroutines(), 0);
    assert!(sim.mod_runtime().unwrap().pending_commands().is_empty());
    assert!(sim.mod_state().is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hot_reload_snapshot_preserves_persistent_mod_state_across_reload_and_resave() {
    let db = ContentStack::mount([sandbox_dir()])
        .expect("mount sandbox")
        .load_database()
        .expect("load db");
    let mut sim = WorldSim::new(db.clone()).expect("boot sim");
    let (runtime, _) = runtime_for_pack_a(&[CAP_MOD_STATE_READ, CAP_MOD_STATE_WRITE]);
    sim.attach_mod_runtime(runtime);
    sim.mod_state_mut()
        .set_flag(&StateKey::parse("mod_a:survived").unwrap(), true);
    sim.mod_state_mut()
        .set_var(&StateKey::parse("mod_a:count").unwrap(), 123);

    let snapshot = sim.hot_reload_snapshot();
    let fresh = WorldSim::new(db).expect("fresh sim");
    let (reloaded, outcome) = fresh
        .restore_hot_reload_snapshot(snapshot)
        .expect("restore hot reload");
    assert!(outcome.state_preserved);
    assert!(
        reloaded
            .mod_state()
            .flag(&StateKey::parse("mod_a:survived").unwrap())
    );
    assert_eq!(
        reloaded
            .mod_state()
            .var(&StateKey::parse("mod_a:count").unwrap()),
        123
    );

    // Subsequent save after hot reload keeps the `.mod_state.json` sidecar intact!
    let dir = temp_dir("hot-reload-sidecar");
    let store = SaveStore::new(&dir);
    store.save_slot(1, &reloaded).expect("save after reload");
    assert!(store.paired_slot_paths(1).unwrap().sidecar_path().exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn battle_turn_tech_damage_and_enemy_attack_hooks_all_fire_and_honor_cancellation() {
    let db = ContentStack::mount([sandbox_dir()])
        .expect("mount sandbox")
        .load_database()
        .expect("load db");
    let sim = WorldSim::new(db.clone()).expect("boot sim");

    // 1. `battle.turn` fires for both party and enemy; canceling skips the turn cleanly.
    let (mut rt_turn, pack_a) = runtime_for_pack_a(&[CAP_SIM_BATTLE]);
    let seen_actors = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let cancel_turns = Arc::new(AtomicBool::new(true));
    let seen_ref = Arc::clone(&seen_actors);
    let cancel_ref = Arc::clone(&cancel_turns);
    rt_turn
        .install_hooks([(
            HookId::new(HOOK_BATTLE_TURN).unwrap(),
            HookMeta {
                layer: 1,
                pack: pack_a.clone(),
                handler_id: "track_and_cancel_turn".to_owned(),
                phase: HookPhase::Before,
                priority: 0,
            },
            PendulumHook::new(move |ctx| {
                if let PendulumHookEvent::BattleTurn { actor_id, .. } = ctx.event() {
                    seen_ref.lock().unwrap().push(actor_id.clone());
                }
                if cancel_ref.load(Ordering::SeqCst) {
                    ctx.cancel().map_err(|e| e.to_string())?;
                }
                Ok(())
            }),
        )])
        .expect("install battle.turn hook");

    let mut battle = start_active_battle(&sim, &db);
    let mut inv = BTreeMap::new();
    let mut sfx = Vec::new();
    battle.party[0].atb = ATB_MAX;
    battle.enemies[0].atb = 0;
    battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        Some(&mut rt_turn),
    );
    // Party turn was canceled: ATB reset to 0 and command menu did NOT open.
    assert_eq!(battle.party[0].atb, 0);
    assert!(battle.menu.is_none());

    // Enemy turn was canceled: ATB reset to 0 and hero took 0 damage.
    let hero_hp_before = battle.party[0].hp;
    battle.enemies[0].atb = ATB_MAX;
    battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        Some(&mut rt_turn),
    );
    assert_eq!(battle.enemies[0].atb, 0);
    assert_eq!(battle.party[0].hp, hero_hp_before);
    assert_eq!(seen_actors.lock().unwrap().len(), 2);

    // 2. Tech damage and enemy physical attack route through `HOOK_BATTLE_DAMAGE`
    //    and `PROVIDER_BATTLE_DAMAGE`.
    let (mut rt_dmg, pack_a) = runtime_for_pack_a(&[CAP_SIM_BATTLE]);
    let dmg_hits = Arc::new(AtomicUsize::new(0));
    let hits_ref = Arc::clone(&dmg_hits);
    rt_dmg
        .install_hooks([(
            HookId::new(HOOK_BATTLE_DAMAGE).unwrap(),
            HookMeta {
                layer: 1,
                pack: pack_a.clone(),
                handler_id: "override_to_77".to_owned(),
                phase: HookPhase::Replace,
                priority: 0,
            },
            PendulumHook::new(move |ctx| {
                hits_ref.fetch_add(1, Ordering::SeqCst);
                if let PendulumHookEvent::BattleDamage { damage, .. } =
                    ctx.event_mut().map_err(|e| e.to_string())?
                {
                    *damage = 77;
                }
                Ok(())
            }),
        )])
        .expect("install damage replace hook");

    // Pick a known offensive single tech on party[0] and execute via menu.
    let mut tech_battle = start_active_battle(&sim, &db);
    let tech_id = tech_battle
        .selectable_techs(0, &db)
        .into_iter()
        .find(|id| {
            db.techs
                .get(id)
                .is_some_and(|t| !t.is_ally_targeted() && !t.steals_item && t.power > 0)
        })
        .expect("sandbox hero has at least one offensive tech");
    tech_battle.party[0].mp = 99;
    tech_battle.party[0].atb = ATB_MAX;
    tech_battle.enemies[0].hp = 500;
    tech_battle.enemies[0].max_hp = 500;
    tech_battle.enemies[0].elemental_affinities.clear();
    tech_battle.enemies[0].atb = 0;

    // Open Command menu -> move down to Tech -> confirm -> select offensive tech -> confirm enemy 0.
    let confirm = InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    };
    let down = InputFrame {
        move_y: 1,
        ..InputFrame::default()
    };
    tech_battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        Some(&mut rt_dmg),
    );
    tech_battle.tick_battle_with_runtime(down, 0, 0, &db, &mut inv, &mut sfx, Some(&mut rt_dmg));
    tech_battle.tick_battle_with_runtime(confirm, 0, 1, &db, &mut inv, &mut sfx, Some(&mut rt_dmg));
    let selectable = tech_battle.selectable_techs(0, &db);
    let target_idx = selectable.iter().position(|id| id == &tech_id).unwrap();
    for _ in 0..target_idx {
        tech_battle.tick_battle_with_runtime(
            down,
            0,
            0,
            &db,
            &mut inv,
            &mut sfx,
            Some(&mut rt_dmg),
        );
        tech_battle.tick_battle_with_runtime(
            InputFrame::default(),
            0,
            1,
            &db,
            &mut inv,
            &mut sfx,
            Some(&mut rt_dmg),
        );
    }
    tech_battle.tick_battle_with_runtime(confirm, 0, 0, &db, &mut inv, &mut sfx, Some(&mut rt_dmg));
    tech_battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        Some(&mut rt_dmg),
    );
    tech_battle.tick_battle_with_runtime(confirm, 0, 0, &db, &mut inv, &mut sfx, Some(&mut rt_dmg));
    assert_eq!(500 - tech_battle.enemies[0].hp, 77);
    assert!(dmg_hits.load(Ordering::SeqCst) >= 1);

    // Enemy physical attack routes through BOTH PROVIDER_BATTLE_DAMAGE (33)
    // AND HOOK_BATTLE_DAMAGE (+10 -> 43).
    let (mut rt_enemy_combo, pack_a) = runtime_for_pack_a(&[CAP_SIM_BATTLE]);
    rt_enemy_combo
        .install_providers([(
            ProviderSlotId::new(PROVIDER_BATTLE_DAMAGE).unwrap(),
            ProviderSource {
                layer: 1,
                pack: pack_a.clone(),
                provider_id: "flat_33".to_owned(),
            },
            PendulumProvider::BattleDamage(Arc::new(|_, _| 33)),
        )])
        .expect("install damage provider");
    rt_enemy_combo
        .install_hooks([(
            HookId::new(HOOK_BATTLE_DAMAGE).unwrap(),
            HookMeta {
                layer: 1,
                pack: pack_a,
                handler_id: "plus_ten".to_owned(),
                phase: HookPhase::After,
                priority: 0,
            },
            PendulumHook::new(|ctx| {
                if let PendulumHookEvent::BattleDamage { damage, .. } =
                    ctx.event_mut().map_err(|e| e.to_string())?
                {
                    *damage = damage.saturating_add(10);
                }
                Ok(())
            }),
        )])
        .expect("install damage hook");
    let mut enemy_battle = start_active_battle(&sim, &db);
    enemy_battle.party[0].hp = 200;
    enemy_battle.party[0].max_hp = 200;
    enemy_battle.party[0].atb = 0;
    enemy_battle.enemies[0].ai_script = None; // fallback physical Strike (100% power_pct)
    enemy_battle.enemies[0].atb = ATB_MAX;
    enemy_battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        Some(&mut rt_enemy_combo),
    );
    assert_eq!(200 - enemy_battle.party[0].hp, 43);

    // Confused party strike AND confused enemy strike both honor PROVIDER_BATTLE_DAMAGE
    // + HOOK_BATTLE_DAMAGE (+10 -> 43), and canceling HOOK_BATTLE_DAMAGE prevents damage.
    let mut confused_battle = start_active_battle(&sim, &db);
    confused_battle.party[0].hp = 200;
    confused_battle.party[0].max_hp = 200;
    confused_battle.enemies[0].hp = 200;
    confused_battle.enemies[0].max_hp = 200;
    confused_battle.enemies[0].elemental_affinities.clear();
    confused_battle.party[0]
        .statuses
        .insert(StatusEffect::Chaos, 3);
    confused_battle.party[0].atb = ATB_MAX;
    confused_battle.enemies[0].atb = 0;
    confused_battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        Some(&mut rt_enemy_combo),
    );
    assert_eq!(200 - confused_battle.enemies[0].hp, 43);

    confused_battle.phase = BattlePhase::Active;
    confused_battle.party[0].atb = 0;
    confused_battle.enemies[0]
        .statuses
        .insert(StatusEffect::Chaos, 3);
    confused_battle.enemies[0].atb = ATB_MAX;
    confused_battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        Some(&mut rt_enemy_combo),
    );
    assert_eq!(200 - confused_battle.party[0].hp, 43);

    // Canceling battle.damage suppresses confused strike damage cleanly.
    let (mut rt_cancel_dmg, pack_a) = runtime_for_pack_a(&[CAP_SIM_BATTLE]);
    rt_cancel_dmg
        .install_hooks([(
            HookId::new(HOOK_BATTLE_DAMAGE).unwrap(),
            HookMeta {
                layer: 1,
                pack: pack_a,
                handler_id: "cancel_confused_dmg".to_owned(),
                phase: HookPhase::Before,
                priority: 0,
            },
            PendulumHook::new(|ctx| ctx.cancel().map_err(|e| e.to_string())),
        )])
        .expect("install cancel damage hook");
    let enemy_hp_before = confused_battle.enemies[0].hp;
    confused_battle.phase = BattlePhase::Active;
    confused_battle.party[0].atb = ATB_MAX;
    confused_battle.enemies[0].atb = 0;
    confused_battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        Some(&mut rt_cancel_dmg),
    );
    assert_eq!(confused_battle.enemies[0].hp, enemy_hp_before);
}

#[test]
fn victory_hook_resolves_before_victory_screen_and_honors_cancellation_and_start_cancellation() {
    let db = ContentStack::mount([sandbox_dir()])
        .expect("mount sandbox")
        .load_database()
        .expect("load db");
    let sim = WorldSim::new(db.clone()).expect("boot sim");

    // 1. Victory hook modifies EXP and gold BEFORE entering `BattlePhase::Victory`,
    //    so displayed rewards and level-ups match awarded rewards.
    let (mut rt_boost, pack_a) = runtime_for_pack_a(&[CAP_SIM_BATTLE]);
    rt_boost
        .install_hooks([(
            HookId::new(HOOK_BATTLE_VICTORY).unwrap(),
            HookMeta {
                layer: 1,
                pack: pack_a,
                handler_id: "boost_victory".to_owned(),
                phase: HookPhase::Before,
                priority: 0,
            },
            PendulumHook::new(|ctx| {
                if let PendulumHookEvent::BattleVictory { exp, gold } =
                    ctx.event_mut().map_err(|e| e.to_string())?
                {
                    *exp = exp.saturating_add(100);
                    *gold = gold.saturating_add(75);
                }
                Ok(())
            }),
        )])
        .expect("install boost hook");

    let mut battle = start_active_battle(&sim, &db);
    let raw_exp = battle.enemies[0].exp_reward;
    let raw_gold = battle.enemies[0].gold_reward;
    battle.enemies[0].hp = 0;
    let mut inv = BTreeMap::new();
    let mut sfx = Vec::new();
    battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        Some(&mut rt_boost),
    );
    let BattlePhase::Victory { ref rewards, .. } = battle.phase else {
        panic!("expected BattlePhase::Victory, got {:?}", battle.phase);
    };
    assert_eq!(rewards.exp, raw_exp + 100);
    assert_eq!(rewards.gold, raw_gold + 75);
    assert!(!rewards.level_ups.is_empty());

    // Confirming victory yields the exact same already-resolved rewards (no double boost).
    let confirm = InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    };
    let outcome = battle.tick_battle_with_runtime(
        confirm,
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        Some(&mut rt_boost),
    );
    let BattleTickOutcome::FinishedVictory(final_rewards) = outcome else {
        panic!("expected FinishedVictory");
    };
    assert_eq!(final_rewards.exp, raw_exp + 100);
    assert_eq!(final_rewards.gold, raw_gold + 75);

    // 2. Canceling `battle.victory` zeroes all victory rewards cleanly.
    let (mut rt_cancel_vic, pack_a) = runtime_for_pack_a(&[CAP_SIM_BATTLE]);
    rt_cancel_vic
        .install_hooks([(
            HookId::new(HOOK_BATTLE_VICTORY).unwrap(),
            HookMeta {
                layer: 1,
                pack: pack_a,
                handler_id: "cancel_victory".to_owned(),
                phase: HookPhase::Before,
                priority: 0,
            },
            PendulumHook::new(|ctx| ctx.cancel().map_err(|e| e.to_string())),
        )])
        .expect("install cancel victory hook");
    let mut canceled_battle = start_active_battle(&sim, &db);
    canceled_battle.enemies[0].hp = 0;
    canceled_battle.tick_battle_with_runtime(
        InputFrame::default(),
        0,
        0,
        &db,
        &mut inv,
        &mut sfx,
        Some(&mut rt_cancel_vic),
    );
    let BattlePhase::Victory { ref rewards, .. } = canceled_battle.phase else {
        panic!("expected Victory phase even when rewards canceled");
    };
    assert_eq!(rewards.exp, 0);
    assert_eq!(rewards.gold, 0);
    assert_eq!(rewards.tech_points, 0);
    assert!(rewards.items.is_empty());

    // 3. Canceling `battle.start` suppresses starting a scripted encounter cleanly.
    let mut custom_db = db;
    let map_id = custom_db.entry_map.clone();
    let script_id = custom_db
        .maps
        .get(&map_id)
        .and_then(|m| m.script.clone())
        .expect("entry map has script");
    let (mut rt_cancel_start, pack_a) = runtime_for_pack_a(&[CAP_SIM_BATTLE]);
    let saw_start = Arc::new(AtomicBool::new(false));
    let saw_ref = Arc::clone(&saw_start);
    rt_cancel_start
        .install_hooks([(
            HookId::new(HOOK_BATTLE_START).unwrap(),
            HookMeta {
                layer: 1,
                pack: pack_a,
                handler_id: "cancel_battle_start".to_owned(),
                phase: HookPhase::Before,
                priority: 0,
            },
            PendulumHook::new(move |ctx| {
                saw_ref.store(true, Ordering::SeqCst);
                ctx.cancel().map_err(|e| e.to_string())
            }),
        )])
        .expect("install cancel battle.start hook");
    // Modify entry map's init script in a fresh copy so entering `map_id` triggers
    // `start_battle` followed by victory-only flag & gold ops.
    let enemy_id = custom_db.enemies.keys().next().unwrap().clone();
    let trigger_src = format!(
        "handler init(\"{map_id}\") {{\n    start_battle(\"cancel_test\", \"{enemy_id}\")\n    set_flag(\"victory_only_flag\", true)\n    give_gold(999)\n}}\n"
    );
    let program = pendulum_core::ScriptProgram::parse(&trigger_src).expect("parse script");
    custom_db.scripts.insert(script_id, program);
    let mut sim_cancel = WorldSim::new(custom_db).expect("boot sim");
    let gold_before_cancel = sim_cancel.gold();
    // Re-enter map AFTER attaching the canceling hook.
    sim_cancel.attach_mod_runtime(rt_cancel_start);
    sim_cancel.enter_map(&map_id, None).expect("re-enter map");
    assert!(saw_start.load(Ordering::SeqCst));
    assert!(
        sim_cancel.active_battle().is_none(),
        "canceled battle.start must not enter battle"
    );
    assert!(
        !sim_cancel.flag("victory_only_flag"),
        "canceled battle.start must abort victory-only script operations"
    );
    assert_eq!(sim_cancel.gold(), gold_before_cancel);
}

#[test]
fn runtime_try_clone_preserves_pending_commands_and_rejects_active_coroutines() {
    let (mut runtime, pack_a) = runtime_for_pack_a(&[CAP_MOD_STATE_WRITE, CAP_SIM_ECONOMY]);
    runtime
        .push_command(1, &pack_a, PendulumModCommand::GrantGold { amount: 40 })
        .expect("push cmd");
    let cloned = runtime
        .try_clone()
        .expect("clone with 0 coroutines succeeds");
    assert_eq!(cloned.pending_commands().len(), 1);

    // With an active coroutine, `try_clone` fails loudly instead of silently diverging.
    let prog = Arc::new(ScriptProgram::<PendulumScriptOp>::new(
        0,
        vec![],
        vec![Instr::Yield(YieldKind::WaitFrames(1)), Instr::Halt],
    ));
    runtime.spawn_coroutine(1, pack_a, prog).expect("spawn");
    assert_eq!(
        runtime.try_clone().unwrap_err(),
        RuntimeCloneError::ActiveCoroutines {
            active_coroutines: 1
        }
    );

    // Even after the coroutine finishes (`active_coroutines() == 0`), `try_clone`
    // refuses to silently reset monotonic `CoroutineId` allocation until an
    // explicit transient reset is performed.
    let _ = runtime.tick_coroutines(1, SchedulerBudget::default());
    let _ = runtime.tick_coroutines(2, SchedulerBudget::default());
    assert_eq!(runtime.active_coroutines(), 0);
    assert_eq!(
        runtime.try_clone().unwrap_err(),
        RuntimeCloneError::CoroutineHistoryCannotBeCloned
    );

    // Explicit reset clone succeeds cleanly, and `reset_transient_state` restores `try_clone`.
    let reset_clone = runtime.clone_with_reset_transient();
    assert_eq!(reset_clone.active_coroutines(), 0);
    assert!(reset_clone.pending_commands().is_empty());
    runtime.reset_transient_state();
    assert!(runtime.try_clone().is_ok());
}

#[test]
fn commit_commands_enforces_state_limits_atomically_before_mutating_state() {
    let db = ContentStack::mount([sandbox_dir()])
        .expect("mount sandbox")
        .load_database()
        .expect("load db");
    let mut sim = WorldSim::new(db).expect("boot sim");
    let (mut runtime, pack_a) = runtime_for_pack_a(&[CAP_MOD_STATE_WRITE, CAP_SIM_ECONOMY]);
    runtime.set_state_limits(StateLimits {
        max_flags: 1,
        ..StateLimits::default()
    });

    // First flag fits within `max_flags = 1`.
    runtime
        .push_command(
            1,
            &pack_a,
            PendulumModCommand::SetFlag {
                key: "mod_a:first".to_owned(),
                value: true,
            },
        )
        .expect("push first");
    runtime
        .commit_commands(Some(&mut sim))
        .expect("commit first fits");
    assert!(
        runtime
            .mod_state()
            .flag(&StateKey::parse("mod_a:first").unwrap())
    );

    // Second flag exceeds `max_flags = 1` -> whole batch (including GrantGold) is rejected!
    let gold_before = sim.gold();
    runtime
        .push_command(
            1,
            &pack_a,
            PendulumModCommand::SetFlag {
                key: "mod_a:second".to_owned(),
                value: true,
            },
        )
        .expect("push second");
    runtime
        .push_command(1, &pack_a, PendulumModCommand::GrantGold { amount: 50 })
        .expect("push gold");
    let err = runtime
        .commit_commands(Some(&mut sim))
        .expect_err("exceeding StateLimits must fail commit_commands");
    assert!(matches!(err, StateError::LimitExceeded { .. }), "{err:?}");
    assert_eq!(sim.gold(), gold_before);
    assert!(
        !runtime
            .mod_state()
            .flag(&StateKey::parse("mod_a:second").unwrap())
    );
}

#[test]
fn restore_save_and_load_slot_install_state_before_map_enter_and_attach_preserves_state() {
    let db = ContentStack::mount([sandbox_dir()])
        .expect("mount sandbox")
        .load_database()
        .expect("load db");
    let dir = temp_dir("restore-before-init");
    let store = SaveStore::new(&dir);

    // Save slot 1 with `mod_a:slot_tag = 42`.
    let mut slot_sim = WorldSim::new(db.clone()).expect("slot sim");
    slot_sim
        .mod_state_mut()
        .set_var(&StateKey::parse("mod_a:slot_tag").unwrap(), 42);
    store.save_slot(1, &slot_sim).expect("save slot 1");

    // Live sim has `mod_a:slot_tag = 7`, a pending `GrantGold(500)`, an active coroutine,
    // and a `field.map_enter` hook recording what `mod_a:slot_tag` it observes on map entry.
    let mut sim = WorldSim::new(db.clone()).expect("live sim");
    let (mut rt, pack_a) = runtime_for_pack_a(&[
        CAP_SIM_FIELD,
        CAP_MOD_STATE_READ,
        CAP_MOD_STATE_WRITE,
        CAP_SIM_ECONOMY,
    ]);
    let observed = Arc::new(std::sync::Mutex::new(Vec::<(String, i64)>::new()));
    let obs_ref = Arc::clone(&observed);
    rt.install_hooks([(
        HookId::new(HOOK_MAP_ENTER).unwrap(),
        HookMeta {
            layer: 1,
            pack: pack_a.clone(),
            handler_id: "observe_map_enter".to_owned(),
            phase: HookPhase::Observe,
            priority: 0,
        },
        PendulumHook::new(move |ctx| {
            let map_id = match ctx.event() {
                PendulumHookEvent::MapEnter { map_id } => map_id.clone(),
                _ => String::new(),
            };
            let tag = ctx.read_mod_var("mod_a:slot_tag")?;
            obs_ref.lock().unwrap().push((map_id, tag));
            Ok(())
        }),
    )])
    .expect("install map_enter hook");
    sim.attach_mod_runtime(rt);
    sim.mod_state_mut()
        .set_var(&StateKey::parse("mod_a:slot_tag").unwrap(), 7);

    // Replacing an attached runtime with a new empty runtime preserves persistent `mod_state`!
    let (mut replacement_rt, _) = runtime_for_pack_a(&[
        CAP_SIM_FIELD,
        CAP_MOD_STATE_READ,
        CAP_MOD_STATE_WRITE,
        CAP_SIM_ECONOMY,
    ]);
    let obs_ref2 = Arc::clone(&observed);
    replacement_rt
        .install_hooks([(
            HookId::new(HOOK_MAP_ENTER).unwrap(),
            HookMeta {
                layer: 1,
                pack: pack_a.clone(),
                handler_id: "observe_map_enter_2".to_owned(),
                phase: HookPhase::Observe,
                priority: 0,
            },
            PendulumHook::new(move |ctx| {
                let map_id = match ctx.event() {
                    PendulumHookEvent::MapEnter { map_id } => map_id.clone(),
                    _ => String::new(),
                };
                let tag = ctx.read_mod_var("mod_a:slot_tag")?;
                obs_ref2.lock().unwrap().push((map_id, tag));
                Ok(())
            }),
        )])
        .expect("install map_enter hook on replacement");
    sim.attach_mod_runtime(replacement_rt);
    assert_eq!(
        sim.mod_state()
            .var(&StateKey::parse("mod_a:slot_tag").unwrap()),
        7
    );

    // 1. Direct `enter_map` fires `field.map_enter` once, and ticking the field does NOT double-fire.
    let map_id = db.entry_map.clone();
    sim.enter_map(&map_id, None).expect("direct enter_map");
    assert_eq!(observed.lock().unwrap().len(), 1);
    assert_eq!(observed.lock().unwrap()[0], (map_id.clone(), 7));
    sim.tick(InputFrame::default());
    assert_eq!(observed.lock().unwrap().len(), 1);

    // 2. Direct `restore_save` clears stale pending commands & coroutines BEFORE map init runs.
    let stale_prog = Arc::new(ScriptProgram::<PendulumScriptOp>::new(
        0,
        vec![],
        vec![Instr::Yield(YieldKind::WaitFrames(2)), Instr::Halt],
    ));
    sim.mod_runtime_mut()
        .unwrap()
        .spawn_coroutine(1, pack_a.clone(), Arc::clone(&stale_prog))
        .expect("spawn stale");
    sim.mod_runtime_mut()
        .unwrap()
        .push_command(1, &pack_a, PendulumModCommand::GrantGold { amount: 500 })
        .expect("push stale gold");
    let clean_save = slot_sim.portable_save_data();
    sim.restore_save(&clean_save).expect("direct restore_save");
    assert_eq!(sim.mod_runtime().unwrap().active_coroutines(), 0);
    assert!(sim.mod_runtime().unwrap().pending_commands().is_empty());
    assert_eq!(sim.gold(), clean_save.gold);

    // 3. `SaveStore::load_slot` installs slot 1's `mod_state` (tag = 42) and clears stale
    //    pending commands BEFORE map init's `field.map_enter` hook fires!
    observed.lock().unwrap().clear();
    sim.mod_runtime_mut()
        .unwrap()
        .push_command(1, &pack_a, PendulumModCommand::GrantGold { amount: 500 })
        .expect("push stale gold before load_slot");
    store.load_slot(1, &mut sim).expect("load slot 1");
    assert_eq!(sim.gold(), clean_save.gold);
    assert_eq!(observed.lock().unwrap().as_slice(), &[(map_id, 42)]);

    let _ = fs::remove_dir_all(&dir);
}
