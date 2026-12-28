//! Targeted regression tests for Phase 3 (`kit-wasm`) & Phase 4 (`kit-ui`)
//! security, determinism, ABI staging, identity verification, fallback
//! isolation, hot-reload preservation, and host ABI behavior.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kit_pack::manifest::PackId;
use kit_runtime::{ProviderSlotId, ProviderSource};
use kit_state::StateKey;
use pendulum_core::{
    ATB_MAX, BattleMode, BattlePhase, BattleState, CAP_MOD_STATE_READ, CAP_WASM_BATTLE,
    CAP_WASM_PROGRESSION, ContentError, ContentStack, Direction, HEADLESS_POST_CRT_FALLBACK_WGSL,
    InputFrame, PROVIDER_BATTLE_DAMAGE, PendulumModRuntime, PendulumProvider, ProviderEvalOutcome,
    ProviderInstallError, SHADER_SLOT_BATTLE_EFFECT, WorldSim, load_stack_shader_overrides,
    pendulum_host_capabilities, pendulum_shader_slots, physical_attack_raw_damage, validate_packs,
};
use serde_json::json;

struct TempPack(PathBuf);

impl TempPack {
    fn overlay(id: &str, extra_manifest: serde_json::Value, files: &[(&str, &[u8])]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pendulum-p34-reg-{id}-{}-{nanos}",
            std::process::id()
        ));
        let mut manifest = json!({
            "schema_version": 1,
            "id": id,
            "name": id,
            "version": "0.1.0",
            "kind": "overlay",
            "requires": { "sandbox": "*" }
        });
        for (k, v) in extra_manifest.as_object().expect("manifest object") {
            manifest[k] = v.clone();
        }
        write_bytes(&dir.join("mod.json"), manifest.to_string().as_bytes());
        for (rel, body) in files {
            write_bytes(&dir.join(rel), body);
        }
        Self(dir)
    }

    fn base_root(id: &str, extra_manifest: serde_json::Value, files: &[(&str, &[u8])]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pendulum-p34-reg-base-{id}-{}-{nanos}",
            std::process::id()
        ));
        let mut manifest = json!({
            "schema_version": 1,
            "id": id,
            "name": id,
            "version": "0.1.0",
            "kind": "base",
            "game": { "pendulum": { "entry_map": "room" } }
        });
        for (k, v) in extra_manifest.as_object().expect("manifest object") {
            manifest[k] = v.clone();
        }
        write_bytes(&dir.join("mod.json"), manifest.to_string().as_bytes());
        let room_map = json!({
            "id": "room",
            "name": "Room",
            "width": 2,
            "height": 2,
            "layers": [],
            "collision": [false, false, false, false]
        });
        write_bytes(&dir.join("maps/room.json"), room_map.to_string().as_bytes());
        for (rel, body) in files {
            write_bytes(&dir.join(rel), body);
        }
        Self(dir)
    }
}

impl Drop for TempPack {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_bytes(path: &Path, body: &[u8]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, body).expect("write");
}

fn sandbox_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox")
}

fn push_uleb(out: &mut Vec<u8>, mut val: usize) {
    loop {
        let mut byte = (val & 0x7f) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

fn push_sleb_i32(out: &mut Vec<u8>, mut val: i32) {
    loop {
        let mut byte = (val & 0x7f) as u8;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        if !done {
            byte |= 0x80;
        }
        out.push(byte);
        if done {
            break;
        }
    }
}

fn push_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    push_uleb(out, payload.len());
    out.extend_from_slice(payload);
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    push_uleb(out, s.len());
    out.extend_from_slice(s.as_bytes());
}

fn wasm_i32_pair_fn(export_name: &str, body: &[u8]) -> Vec<u8> {
    let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();
    push_section(&mut wasm, 1, &[1, 0x60, 2, 0x7f, 0x7f, 1, 0x7f]);
    push_section(&mut wasm, 3, &[1, 0]);
    let mut exp = vec![1];
    push_str(&mut exp, export_name);
    exp.push(0x00);
    exp.push(0x00);
    push_section(&mut wasm, 7, &exp);
    let mut fn_body = vec![0];
    fn_body.extend_from_slice(body);
    fn_body.push(0x0b);
    let mut code = vec![1];
    push_uleb(&mut code, fn_body.len());
    code.extend_from_slice(&fn_body);
    push_section(&mut wasm, 10, &code);
    wasm
}

/// Builds a WASM module with a mutable i32 global initialized to 0 that
/// increments the global on every call and returns `global + 10`.
fn wasm_stateful_global_counter(export_name: &str) -> Vec<u8> {
    let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();
    push_section(&mut wasm, 1, &[1, 0x60, 2, 0x7f, 0x7f, 1, 0x7f]);
    push_section(&mut wasm, 3, &[1, 0]);
    // Global section: 1 mutable i32 = 0
    push_section(&mut wasm, 6, &[1, 0x7f, 0x01, 0x41, 0x00, 0x0b]);
    let mut exp = vec![1];
    push_str(&mut exp, export_name);
    exp.push(0x00);
    exp.push(0x00);
    push_section(&mut wasm, 7, &exp);
    // global.set 0 (global.get 0 + 1); return global.get 0 + 10
    let body = &[
        0x23, 0x00, // global.get 0
        0x41, 0x01, // i32.const 1
        0x6a, // i32.add
        0x24, 0x00, // global.set 0
        0x23, 0x00, // global.get 0
        0x41, 0x0a, // i32.const 10
        0x6a, // i32.add
    ];
    let mut fn_body = vec![0];
    fn_body.extend_from_slice(body);
    fn_body.push(0x0b);
    let mut code = vec![1];
    push_uleb(&mut code, fn_body.len());
    code.extend_from_slice(&fn_body);
    push_section(&mut wasm, 10, &code);
    wasm
}

/// Builds a WASM module with wrong arity `(i32) -> i32`.
fn wasm_wrong_signature(export_name: &str) -> Vec<u8> {
    let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();
    push_section(&mut wasm, 1, &[1, 0x60, 1, 0x7f, 1, 0x7f]);
    push_section(&mut wasm, 3, &[1, 0]);
    let mut exp = vec![1];
    push_str(&mut exp, export_name);
    exp.push(0x00);
    exp.push(0x00);
    push_section(&mut wasm, 7, &exp);
    let fn_body = &[0, 0x20, 0x00, 0x0b];
    let mut code = vec![1];
    push_uleb(&mut code, fn_body.len());
    code.extend_from_slice(fn_body);
    push_section(&mut wasm, 10, &code);
    wasm
}

/// Builds a WASM module exporting a `memory` under `export_name` (not a func!).
fn wasm_exporting_memory(export_name: &str) -> Vec<u8> {
    let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();
    push_section(&mut wasm, 5, &[1, 0x00, 1]); // 1 memory, min 1 page
    let mut exp = vec![1];
    push_str(&mut exp, export_name);
    exp.push(0x02); // ExternalKind::Memory
    exp.push(0x00);
    push_section(&mut wasm, 7, &exp);
    wasm
}

/// Builds a WASM module importing `"pendulum".<host_fn>` `(i32, i32) -> i32`,
/// placing `mem_bytes` at offset 0 of exported `"memory"`, and calling
/// `host_fn(ptr, len) + 100`.
fn wasm_calling_state_host(
    host_fn: &str,
    export_name: &str,
    mem_bytes: &[u8],
    ptr: i32,
    len: i32,
) -> Vec<u8> {
    let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();
    // Type 0: (i32, i32) -> i32
    push_section(&mut wasm, 1, &[1, 0x60, 2, 0x7f, 0x7f, 1, 0x7f]);
    // Import section: pendulum.<host_fn> -> func type 0
    let mut imp = vec![1];
    push_str(&mut imp, "pendulum");
    push_str(&mut imp, host_fn);
    imp.push(0x00); // func
    imp.push(0x00); // type 0
    push_section(&mut wasm, 2, &imp);
    // Function section: local func 1 -> type 0
    push_section(&mut wasm, 3, &[1, 0]);
    // Memory section: 1 page
    push_section(&mut wasm, 5, &[1, 0x00, 1]);
    // Export section: "memory" (mem 0) + export_name (func 1)
    let mut exp = vec![2];
    push_str(&mut exp, "memory");
    exp.push(0x02);
    exp.push(0x00);
    push_str(&mut exp, export_name);
    exp.push(0x00);
    exp.push(0x01);
    push_section(&mut wasm, 7, &exp);
    // Code section: call 0(ptr, len) + 100
    let mut fn_body = vec![0];
    fn_body.push(0x41);
    push_sleb_i32(&mut fn_body, ptr);
    fn_body.push(0x41);
    push_sleb_i32(&mut fn_body, len);
    fn_body.extend_from_slice(&[0x10, 0x00]); // call 0
    fn_body.push(0x41);
    push_sleb_i32(&mut fn_body, 100);
    fn_body.push(0x6a); // i32.add
    fn_body.push(0x0b); // end
    let mut code = vec![1];
    push_uleb(&mut code, fn_body.len());
    code.extend_from_slice(&fn_body);
    push_section(&mut wasm, 10, &code);
    // Active data segment at offset 0
    let mut data = vec![1, 0x00, 0x41, 0x00, 0x0b];
    push_uleb(&mut data, mem_bytes.len());
    data.extend_from_slice(mem_bytes);
    push_section(&mut wasm, 11, &data);
    wasm
}

fn step_player_attack_and_read_damage(sim: &mut WorldSim) -> u32 {
    let db = sim.db().clone();
    let enemy_id = db.enemies.keys().next().expect("sandbox enemy").clone();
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
        "p34_reg_battle",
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
        battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
    }
    battle.party[0].atb = ATB_MAX;
    battle.enemies[0].atb = 0;
    let initial_hp = battle.enemies[0].hp;

    for _ in 0..60 {
        battle.tick_battle_with_runtime(
            InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            },
            0,
            0,
            &db,
            &mut inv,
            &mut sfx,
            sim.mod_runtime_mut(),
        );
        if battle.enemies[0].hp < initial_hp {
            return initial_hp - battle.enemies[0].hp;
        }
    }
    panic!("player attack never landed");
}

#[test]
fn cross_pack_call_fuel_unset_or_null_is_rejected_with_offending_writer() {
    let wasm = wasm_i32_pair_fn("dmg", &[0x41, 0x2a]);
    let owner_rules = json!({
        "wasm_providers": {
            "battle.damage_model": {
                "module": "wasm/dmg.wasm",
                "export": "dmg",
                "call_fuel": 5000
            }
        }
    });
    let owner = TempPack::overlay(
        "fuel_owner",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            (
                "patches/rules/wasm.json",
                owner_rules.to_string().as_bytes(),
            ),
            ("assets/wasm/dmg.wasm", &wasm),
        ],
    );

    // Case 1: another pack removes `call_fuel` via `$unset`.
    let unset_patch = json!({
        "wasm_providers": {
            "battle.damage_model": {
                "call_fuel": { "$unset": true }
            }
        }
    });
    let unsetter = TempPack::overlay(
        "fuel_unsetter",
        json!({ "load_after": ["fuel_owner"] }),
        &[(
            "patches/rules/wasm.json",
            unset_patch.to_string().as_bytes(),
        )],
    );
    let report = validate_packs(&[sandbox_dir(), owner.0.clone(), unsetter.0.clone()]);
    assert!(!report.is_ok(), "cross-pack call_fuel $unset must fail");
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.wasm" && d.message.contains("fuel_unsetter")),
        "expected diagnostic naming offending pack `fuel_unsetter`, got: {:?}",
        report.diagnostics
    );

    // Case 2: another pack clears `call_fuel` via `null`.
    let null_patch = json!({
        "wasm_providers": {
            "battle.damage_model": {
                "call_fuel": null
            }
        }
    });
    let nuller = TempPack::overlay(
        "fuel_nuller",
        json!({ "load_after": ["fuel_owner"] }),
        &[("patches/rules/wasm.json", null_patch.to_string().as_bytes())],
    );
    let report2 = validate_packs(&[sandbox_dir(), owner.0.clone(), nuller.0.clone()]);
    assert!(!report2.is_ok(), "cross-pack call_fuel null must fail");
    assert!(
        report2
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.wasm" && d.message.contains("fuel_nuller")),
        "expected diagnostic naming offending pack `fuel_nuller`, got: {:?}",
        report2.diagnostics
    );
}

#[test]
fn base_root_executable_wasm_is_rejected_to_preserve_vanilla_save_isolation() {
    let wasm = wasm_i32_pair_fn("dmg", &[0x41, 0x2a]);
    let rules = json!({
        "wasm_providers": {
            "battle.damage_model": {
                "module": "wasm/dmg.wasm",
                "export": "dmg"
            }
        }
    });
    let base = TempPack::base_root(
        "base_with_wasm",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            ("rules/wasm.json", rules.to_string().as_bytes()),
            ("wasm/dmg.wasm", &wasm),
        ],
    );
    let stack = ContentStack::mount([base.0.clone()]).expect("mount");
    let err = stack
        .load_database()
        .expect_err("base root executable WASM must fail");
    assert!(
        matches!(err, ContentError::Wasm { ref issues } if issues.iter().any(|i| i.message.contains("base root pack"))),
        "unexpected error: {err:?}"
    );
}

#[test]
fn stateful_wasm_guest_is_pure_across_calls_ui_queries_clones_and_resets() {
    let stateful_exp = wasm_stateful_global_counter("next_exp");
    let infinite_dmg = wasm_i32_pair_fn("spin", &[0x03, 0x40, 0x0c, 0x00, 0x0b, 0x41, 0x01]);
    let rules = json!({
        "wasm_providers": {
            "progression.curve": {
                "module": "wasm/stateful_exp.wasm",
                "export": "next_exp"
            },
            "battle.damage_model": {
                "module": "wasm/spin.wasm",
                "export": "spin",
                "call_fuel": 200
            }
        }
    });
    let overlay = TempPack::overlay(
        "stateful_and_spin",
        json!({ "capabilities": [CAP_WASM_BATTLE, CAP_WASM_PROGRESSION] }),
        &[
            ("patches/rules/wasm.json", rules.to_string().as_bytes()),
            ("assets/wasm/stateful_exp.wasm", &stateful_exp),
            ("assets/wasm/spin.wasm", &infinite_dmg),
        ],
    );

    let stack = ContentStack::mount([sandbox_dir(), overlay.0.clone()]).expect("mount");
    let db = stack.load_database().expect("load db");
    let mut sim_a = stack.boot_world_sim(db).expect("boot sim");
    let sim_b = sim_a.clone();

    // 1. Fresh per-call instantiation keeps mutable-global guest 100% pure across repeated calls & UI queries!
    let hero_id = sim_a.party()[0].clone();
    let status_1 = sim_a.character_status(&hero_id).expect("status 1");
    let status_2 = sim_a.character_status(&hero_id).expect("status 2");
    assert_eq!(status_1.exp_to_next, 11, "first call must yield 0+1+10=11");
    assert_eq!(
        status_2.exp_to_next, 11,
        "repeated UI query must not mutate WASM global state"
    );

    // 2. Poisoning in sim_a MUST NOT poison cloned sim_b!
    assert_eq!(
        sim_a
            .mod_runtime()
            .unwrap()
            .battle_damage_provider_eval(20, 5),
        ProviderEvalOutcome::Faulted
    );
    assert!(
        !sim_a.mod_runtime().unwrap().wasm_notices().is_empty(),
        "sim_a must record fault notice"
    );
    assert!(
        sim_b.mod_runtime().unwrap().wasm_notices().is_empty(),
        "cloned sim_b must remain independent and unpoisoned"
    );

    // 3. reset_transient_state clears poison state & notices cleanly.
    sim_a.reset_mod_runtime_transient_state();
    assert!(sim_a.mod_runtime().unwrap().wasm_notices().is_empty());
    // Calling again after reset re-runs and records a fresh notice (proving poison was cleared).
    assert_eq!(
        sim_a
            .mod_runtime()
            .unwrap()
            .battle_damage_provider_eval(20, 5),
        ProviderEvalOutcome::Faulted
    );
    assert_eq!(sim_a.mod_runtime().unwrap().wasm_notices().len(), 1);
}

#[test]
fn faulted_wasm_provider_falls_back_straight_to_vanilla_skipping_competing_expr_formula() {
    let infinite = wasm_i32_pair_fn("spin", &[0x03, 0x40, 0x0c, 0x00, 0x0b, 0x41, 0x01]);
    let rules = json!({
        "formulas": {
            "battle.physical_damage": "9999",
            "progression.exp_for_next_level": "8888"
        },
        "wasm_providers": {
            "battle.damage_model": {
                "module": "wasm/spin.wasm",
                "export": "spin",
                "call_fuel": 200
            },
            "progression.curve": {
                "module": "wasm/spin.wasm",
                "export": "spin",
                "call_fuel": 200
            }
        }
    });
    let overlay = TempPack::overlay(
        "fault_with_formula",
        json!({ "capabilities": [CAP_WASM_BATTLE, CAP_WASM_PROGRESSION] }),
        &[
            ("patches/rules/wasm.json", rules.to_string().as_bytes()),
            ("assets/wasm/spin.wasm", &infinite),
        ],
    );

    let stack = ContentStack::mount([sandbox_dir(), overlay.0.clone()]).expect("mount");
    let db = stack.load_database().expect("load db");
    let mut sim = stack.boot_world_sim(db).expect("boot sim");

    // Vanilla progression EXP for level 1 (must NOT be 8888 from competing kit-expr formula!).
    let hero_id = sim.party()[0].clone();
    let status = sim.character_status(&hero_id).expect("status");
    assert_ne!(
        status.exp_to_next, 8888,
        "faulted WASM must NOT fall through to competing kit-expr formula"
    );

    // Vanilla physical damage (must NOT be 9999 from competing kit-expr formula!).
    let dmg = step_player_attack_and_read_damage(&mut sim);
    assert_ne!(
        dmg, 9999,
        "faulted WASM battle damage must NOT fall through to competing kit-expr formula"
    );
    let hero_power = sim
        .db()
        .characters
        .get(&hero_id)
        .map(|c| c.base_stats.power)
        .unwrap_or(10);
    let enemy_def = sim
        .db()
        .enemies
        .values()
        .next()
        .map(|e| e.stats.defense)
        .unwrap_or(0);
    let vanilla_approx = physical_attack_raw_damage(hero_power, enemy_def);
    assert!(
        dmg < 1000 && vanilla_approx > 0,
        "expected vanilla-range damage, got {dmg}"
    );
}

#[test]
fn staging_rejects_wrong_abi_signature_non_func_export_and_oversized_assets() {
    // 1. Wrong function signature `(i32) -> i32`.
    let wrong_sig = wasm_wrong_signature("bad_sig");
    let overlay_sig = TempPack::overlay(
        "wrong_sig",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            (
                "patches/rules/wasm.json",
                json!({
                    "wasm_providers": {
                        "battle.damage_model": { "module": "wasm/bad.wasm", "export": "bad_sig" }
                    }
                })
                .to_string()
                .as_bytes(),
            ),
            ("assets/wasm/bad.wasm", &wrong_sig),
        ],
    );
    let report = validate_packs(&[sandbox_dir(), overlay_sig.0.clone()]);
    assert!(!report.is_ok(), "wrong WASM signature must fail staging");
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.wasm" && d.message.contains("signature")),
        "expected ABI signature diagnostic, got: {:?}",
        report.diagnostics
    );

    // 2. Exported `memory` instead of `func`.
    let mem_exp = wasm_exporting_memory("not_a_fn");
    let overlay_mem = TempPack::overlay(
        "mem_exp",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            (
                "patches/rules/wasm.json",
                json!({
                    "wasm_providers": {
                        "battle.damage_model": { "module": "wasm/mem.wasm", "export": "not_a_fn" }
                    }
                })
                .to_string()
                .as_bytes(),
            ),
            ("assets/wasm/mem.wasm", &mem_exp),
        ],
    );
    let report_mem = validate_packs(&[sandbox_dir(), overlay_mem.0.clone()]);
    assert!(!report_mem.is_ok(), "memory export must fail staging");
    assert!(
        report_mem
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.wasm" && d.message.contains("must be a function")),
        "expected non-function export diagnostic, got: {:?}",
        report_mem.diagnostics
    );

    // 3. Oversized `.wasm` (> 2 MiB) & oversized `.wgsl` (> 64 KiB) rejected via bounded reads.
    let big_wasm = vec![0u8; 2 * 1024 * 1024 + 16];
    let overlay_big_wasm = TempPack::overlay(
        "big_wasm",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            (
                "patches/rules/wasm.json",
                json!({
                    "wasm_providers": {
                        "battle.damage_model": { "module": "wasm/big.wasm", "export": "dmg" }
                    }
                })
                .to_string()
                .as_bytes(),
            ),
            ("assets/wasm/big.wasm", &big_wasm),
        ],
    );
    let report_big_wasm = validate_packs(&[sandbox_dir(), overlay_big_wasm.0.clone()]);
    assert!(!report_big_wasm.is_ok());
    assert!(
        report_big_wasm
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.wasm" && d.message.contains("exceeding maximum")),
        "expected bounded size-cap diagnostic, got: {:?}",
        report_big_wasm.diagnostics
    );

    let big_wgsl = " ".repeat(70 * 1024);
    let overlay_big_wgsl = TempPack::overlay(
        "big_wgsl",
        json!({}),
        &[("assets/shaders/battle.effect.wgsl", big_wgsl.as_bytes())],
    );
    let stack = ContentStack::mount([sandbox_dir(), overlay_big_wgsl.0.clone()]).expect("mount");
    let outcome = load_stack_shader_overrides(
        stack.content(),
        pendulum_shader_slots(HEADLESS_POST_CRT_FALLBACK_WGSL),
    );
    assert_eq!(outcome.load_errors.len(), 1);
    assert_eq!(outcome.load_errors[0].slot_id, SHADER_SLOT_BATTLE_EFFECT);
    assert!(
        outcome.load_errors[0].message.contains("exceeding maximum"),
        "expected real bounded size error, got: {}",
        outcome.load_errors[0].message
    );
    // BoundedPackSource also enforces the 64 KiB cap during stack_fingerprint!
    let fp_err = stack
        .stack_fingerprint()
        .expect_err("oversized wgsl must also be refused during stack_fingerprint");
    assert!(
        fp_err.to_string().contains("exceeding maximum"),
        "expected bounded size error in stack_fingerprint, got: {fp_err}"
    );
}

#[test]
fn staged_wasm_is_retained_from_load_database_through_boot_and_identity_is_checked() {
    let wasm = wasm_i32_pair_fn("dmg", &[0x41, 0xcd, 0x00]); // returns 77 (sleb128)
    let overlay = TempPack::overlay(
        "cached_wasm",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            (
                "patches/rules/wasm.json",
                json!({
                    "wasm_providers": {
                        "battle.damage_model": { "module": "wasm/dmg.wasm", "export": "dmg" }
                    }
                })
                .to_string()
                .as_bytes(),
            ),
            ("assets/wasm/dmg.wasm", &wasm),
        ],
    );
    let stack = ContentStack::mount([sandbox_dir(), overlay.0.clone()]).expect("mount");
    let db = stack
        .load_database()
        .expect("load db stages and caches wasm");

    // Delete the `.wasm` file from disk AFTER `load_database()` verified/cached it!
    fs::remove_file(overlay.0.join("assets/wasm/dmg.wasm")).expect("remove disk wasm");

    // `boot_world_sim` must activate the retained staged module without re-reading disk!
    let sim = stack
        .boot_world_sim(db)
        .expect("boot_world_sim uses retained staged module");
    assert_eq!(
        sim.mod_runtime()
            .unwrap()
            .battle_damage_provider_eval(10, 5),
        ProviderEvalOutcome::Value(77)
    );

    // Public `install_providers` rejects a tampered WasmProviderHandle with mismatched owner/slot.
    let slot = ProviderSlotId::new(PROVIDER_BATTLE_DAMAGE).unwrap();
    let reg = sim.mod_runtime().unwrap().provider(&slot).unwrap();
    let handle = match &reg.provider {
        PendulumProvider::WasmBattleDamage(h) => Arc::clone(h),
        other => panic!("expected WasmBattleDamage, got {other:?}"),
    };
    let mut fresh_rt =
        PendulumModRuntime::from_content_stack(&stack, &pendulum_host_capabilities()).unwrap();
    let forged_source = ProviderSource {
        layer: 99,
        pack: PackId::new("cached_wasm").unwrap(),
        provider_id: "forged".to_owned(),
    };
    let errs = fresh_rt
        .install_providers([(
            slot,
            forged_source,
            PendulumProvider::WasmBattleDamage(handle),
        )])
        .expect_err("mismatched WASM handle identity must be rejected");
    assert!(
        errs.iter()
            .any(|e| matches!(e, ProviderInstallError::WasmIdentityMismatch { .. })),
        "expected WasmIdentityMismatch, got: {errs:?}"
    );
}

#[test]
fn incompatible_hot_reload_preserves_fresh_stacks_wasm_mod_runtime() {
    let wasm = wasm_i32_pair_fn("dmg", &[0x41, 0x37]); // returns 55
    let overlay = TempPack::overlay(
        "reload_wasm",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            (
                "patches/rules/wasm.json",
                json!({
                    "wasm_providers": {
                        "battle.damage_model": { "module": "wasm/dmg.wasm", "export": "dmg" }
                    }
                })
                .to_string()
                .as_bytes(),
            ),
            ("assets/wasm/dmg.wasm", &wasm),
        ],
    );
    let stack = ContentStack::mount([sandbox_dir(), overlay.0.clone()]).expect("mount");
    let db = stack.load_database().expect("load db");
    let sim = stack.boot_world_sim(db).expect("boot sim");

    // Fabricate an incompatible snapshot referencing a deleted map so hot reload falls back to reset_after_reload.
    let mut snapshot = sim.hot_reload_snapshot();
    snapshot.save.map_id = "nonexistent_removed_map".to_owned();
    let (reloaded, info) = sim
        .restore_hot_reload_snapshot(snapshot)
        .expect("incompatible reload falls back cleanly");
    assert!(!info.state_preserved);
    assert_eq!(
        reloaded
            .mod_runtime()
            .expect("fresh stack's mod_runtime MUST be preserved on incompatible reload")
            .battle_damage_provider_eval(10, 2),
        ProviderEvalOutcome::Value(55)
    );
}

#[test]
fn merged_theme_limit_overflow_is_rejected_with_attribution() {
    // ThemeLimits::default().max_colors == 256, and pendulum_default_moddable_theme()
    // already contains 12 built-in colors. Supplying 250 distinct pack colors fits
    // standalone (250 <= 256) but overflows when merged (262 > 256)!
    let mut colors = serde_json::Map::new();
    for i in 0..250 {
        colors.insert(format!("custom.c{i}"), json!("#112233"));
    }
    let overlay = TempPack::overlay(
        "too_many_merged_colors",
        json!({}),
        &[(
            "patches/themes/huge.json",
            json!({ "colors": colors }).to_string().as_bytes(),
        )],
    );
    let report = validate_packs(&[sandbox_dir(), overlay.0.clone()]);
    assert!(!report.is_ok(), "merged theme > 256 colors must fail");
    assert!(
        report.diagnostics.iter().any(|d| d.code == "vfs.theme"
            && d.message.contains("merged moddable theme")
            && d.file.is_some()),
        "expected attributed merged theme limit error, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn wasm_host_abi_read_flag_and_read_var_enforce_capabilities_namespaces_utf8_and_fuel() {
    // 1. Own namespace read_flag & read_var succeed when CAP_MOD_STATE_READ is granted.
    let own_flag_key = b"abi_mod:boost_on";
    let own_var_key = b"abi_mod:bonus_exp";
    let flag_wasm = wasm_calling_state_host(
        "read_flag",
        "dmg",
        own_flag_key,
        0,
        own_flag_key.len() as i32,
    );
    let var_wasm =
        wasm_calling_state_host("read_var", "exp", own_var_key, 0, own_var_key.len() as i32);
    let overlay_ok = TempPack::overlay(
        "abi_mod",
        json!({ "capabilities": [CAP_WASM_BATTLE, CAP_WASM_PROGRESSION, CAP_MOD_STATE_READ] }),
        &[
            (
                "patches/rules/wasm.json",
                json!({
                    "wasm_providers": {
                        "battle.damage_model": { "module": "wasm/flag.wasm", "export": "dmg" },
                        "progression.curve": { "module": "wasm/var.wasm", "export": "exp" }
                    }
                })
                .to_string()
                .as_bytes(),
            ),
            ("assets/wasm/flag.wasm", &flag_wasm),
            ("assets/wasm/var.wasm", &var_wasm),
        ],
    );
    let stack = ContentStack::mount([sandbox_dir(), overlay_ok.0.clone()]).expect("mount");
    let db = stack.load_database().expect("load db");
    let mut sim = stack.boot_world_sim(db).expect("boot sim");
    sim.mod_state_mut()
        .set_flag(&StateKey::parse("abi_mod:boost_on").unwrap(), true);
    sim.mod_state_mut()
        .set_var(&StateKey::parse("abi_mod:bonus_exp").unwrap(), 42);
    assert_eq!(
        sim.mod_runtime()
            .unwrap()
            .battle_damage_provider_eval(10, 5),
        ProviderEvalOutcome::Value(101), // 1 + 100
        "read_flag on own namespace must return 1"
    );
    assert_eq!(
        sim.mod_runtime()
            .unwrap()
            .progression_exp_provider_eval(1, 20),
        ProviderEvalOutcome::Value(142), // 42 + 100
        "read_var on own namespace must return 42"
    );

    // 2. Foreign namespace read_flag without CAP_MOD_STATE_READ_ANY traps & poisons!
    let foreign_key = b"other_mod:secret";
    let foreign_wasm =
        wasm_calling_state_host("read_flag", "dmg", foreign_key, 0, foreign_key.len() as i32);
    let overlay_foreign = TempPack::overlay(
        "foreign_reader",
        json!({ "capabilities": [CAP_WASM_BATTLE, CAP_MOD_STATE_READ] }),
        &[
            (
                "patches/rules/wasm.json",
                json!({
                    "wasm_providers": {
                        "battle.damage_model": { "module": "wasm/foreign.wasm", "export": "dmg" }
                    }
                })
                .to_string()
                .as_bytes(),
            ),
            ("assets/wasm/foreign.wasm", &foreign_wasm),
        ],
    );
    let stack_f = ContentStack::mount([sandbox_dir(), overlay_foreign.0.clone()]).expect("mount");
    let db_f = stack_f.load_database().expect("load db");
    let sim_f = stack_f.boot_world_sim(db_f).expect("boot sim");
    assert_eq!(
        sim_f
            .mod_runtime()
            .unwrap()
            .battle_damage_provider_eval(10, 5),
        ProviderEvalOutcome::Faulted
    );
    assert!(
        sim_f
            .mod_runtime()
            .unwrap()
            .wasm_notices()
            .iter()
            .any(|n| n.contains("foreign state namespace")),
        "expected foreign namespace fault notice, got: {:?}",
        sim_f.mod_runtime().unwrap().wasm_notices()
    );

    // 3. Missing CAP_MOD_STATE_READ traps & poisons cleanly!
    let overlay_no_cap = TempPack::overlay(
        "no_read_cap",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            (
                "patches/rules/wasm.json",
                json!({
                    "wasm_providers": {
                        "battle.damage_model": { "module": "wasm/flag.wasm", "export": "dmg" }
                    }
                })
                .to_string()
                .as_bytes(),
            ),
            ("assets/wasm/flag.wasm", &flag_wasm),
        ],
    );
    let stack_nc = ContentStack::mount([sandbox_dir(), overlay_no_cap.0.clone()]).expect("mount");
    let db_nc = stack_nc.load_database().expect("load db");
    let sim_nc = stack_nc.boot_world_sim(db_nc).expect("boot sim");
    assert_eq!(
        sim_nc
            .mod_runtime()
            .unwrap()
            .battle_damage_provider_eval(10, 5),
        ProviderEvalOutcome::Faulted
    );

    // 4. Negative pointer & invalid UTF-8 trap cleanly!
    let neg_ptr_wasm = wasm_calling_state_host("read_var", "exp", b"neg_mod:x", -1, 4);
    let bad_utf8_wasm = wasm_calling_state_host("read_flag", "dmg", &[0xFF, 0xFE, 0xFD], 0, 3);
    let overlay_bad_mem = TempPack::overlay(
        "bad_mem_mod",
        json!({ "capabilities": [CAP_WASM_BATTLE, CAP_WASM_PROGRESSION, CAP_MOD_STATE_READ] }),
        &[
            (
                "patches/rules/wasm.json",
                json!({
                    "wasm_providers": {
                        "battle.damage_model": { "module": "wasm/utf8.wasm", "export": "dmg" },
                        "progression.curve": { "module": "wasm/neg.wasm", "export": "exp" }
                    }
                })
                .to_string()
                .as_bytes(),
            ),
            ("assets/wasm/utf8.wasm", &bad_utf8_wasm),
            ("assets/wasm/neg.wasm", &neg_ptr_wasm),
        ],
    );
    let stack_bm = ContentStack::mount([sandbox_dir(), overlay_bad_mem.0.clone()]).expect("mount");
    let db_bm = stack_bm.load_database().expect("load db");
    let sim_bm = stack_bm.boot_world_sim(db_bm).expect("boot sim");
    assert_eq!(
        sim_bm
            .mod_runtime()
            .unwrap()
            .battle_damage_provider_eval(10, 5),
        ProviderEvalOutcome::Faulted
    );
    assert_eq!(
        sim_bm
            .mod_runtime()
            .unwrap()
            .progression_exp_provider_eval(1, 20),
        ProviderEvalOutcome::Faulted
    );

    // 5. Host call charges non-zero fuel (call_fuel = 1 cannot pay step_cost = 4 for read_flag).
    let overlay_low_fuel = TempPack::overlay(
        "abi_mod",
        json!({ "capabilities": [CAP_WASM_BATTLE, CAP_MOD_STATE_READ] }),
        &[
            (
                "patches/rules/wasm.json",
                json!({
                    "wasm_providers": {
                        "battle.damage_model": {
                            "module": "wasm/flag.wasm",
                            "export": "dmg",
                            "call_fuel": 1
                        }
                    }
                })
                .to_string()
                .as_bytes(),
            ),
            ("assets/wasm/flag.wasm", &flag_wasm),
        ],
    );
    let stack_lf = ContentStack::mount([sandbox_dir(), overlay_low_fuel.0.clone()]).expect("mount");
    let db_lf = stack_lf.load_database().expect("load db");
    let sim_lf = stack_lf.boot_world_sim(db_lf).expect("boot sim");
    assert_eq!(
        sim_lf
            .mod_runtime()
            .unwrap()
            .battle_damage_provider_eval(10, 5),
        ProviderEvalOutcome::Faulted,
        "call_fuel=1 must exhaust fuel during read_flag host call"
    );
}

#[test]
fn observational_ui_and_oracle_queries_never_poison_gameplay_wasm() {
    // Conditional trap WASM: traps (`unreachable` = 0x00) when level == 1,
    // returns 333 when level != 1!
    let mut body = vec![0x20, 0x00, 0x41, 0x01, 0x46, 0x04, 0x40, 0x00, 0x0b, 0x41];
    push_sleb_i32(&mut body, 333);
    let cond_trap_wasm = wasm_i32_pair_fn("next_exp", &body);
    let overlay = TempPack::overlay(
        "cond_trap_prog",
        json!({ "capabilities": [CAP_WASM_PROGRESSION] }),
        &[
            (
                "patches/rules/wasm.json",
                json!({
                    "wasm_providers": {
                        "progression.curve": {
                            "module": "wasm/cond_trap.wasm",
                            "export": "next_exp"
                        }
                    }
                })
                .to_string()
                .as_bytes(),
            ),
            ("assets/wasm/cond_trap.wasm", &cond_trap_wasm),
        ],
    );

    let stack = ContentStack::mount([sandbox_dir(), overlay.0.clone()]).expect("mount");
    let db = stack.load_database().expect("load db");
    let sim_observed = stack.boot_world_sim(db.clone()).expect("boot sim A");
    let sim_unobserved = stack.boot_world_sim(db).expect("boot sim B");

    let hero_id = sim_observed.party()[0].clone();
    let _status = sim_observed.character_status(&hero_id).expect("status");
    let _cum_exp = sim_observed.character_cumulative_exp(&hero_id);
    assert!(
        sim_observed
            .mod_runtime()
            .unwrap()
            .wasm_notices()
            .is_empty(),
        "observational UI/oracle queries must not record gameplay poison notices"
    );

    let eval_observed = sim_observed
        .mod_runtime()
        .unwrap()
        .progression_exp_provider_eval(2, 100);
    let eval_unobserved = sim_unobserved
        .mod_runtime()
        .unwrap()
        .progression_exp_provider_eval(2, 100);
    assert_eq!(eval_observed, ProviderEvalOutcome::Value(333));
    assert_eq!(eval_observed, eval_unobserved);
}

#[test]
fn cross_category_theme_token_name_collision_attributes_error_to_exact_pack_and_doc() {
    let pack_a = TempPack::overlay(
        "theme_color_pack",
        json!({}),
        &[(
            "patches/themes/colors_a.json",
            json!({ "colors": { "shared.key": "#112233" } })
                .to_string()
                .as_bytes(),
        )],
    );
    let pack_b = TempPack::overlay(
        "theme_spacing_pack",
        json!({}),
        &[(
            "patches/themes/spacing_b.json",
            json!({ "spacing": { "shared.key": 9999 } })
                .to_string()
                .as_bytes(),
        )],
    );
    let report = validate_packs(&[sandbox_dir(), pack_a.0.clone(), pack_b.0.clone()]);
    assert!(!report.is_ok());
    let theme_diag = report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.theme")
        .expect("expected vfs.theme diagnostic");
    let file_str = theme_diag
        .file
        .as_ref()
        .expect("expected attributed file")
        .display()
        .to_string();
    assert!(
        file_str.contains("spacing_b.json"),
        "expected attribution to spacing_b.json, got: {file_str}"
    );
}
