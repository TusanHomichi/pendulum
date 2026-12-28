//! End-to-end integration tests for Phase 3 (`kit-wasm` sandboxed battle &
//! progression providers) and Phase 4 (`kit-ui` themes, logical audio cues,
//! validated `.wgsl` shader overrides, and `SaveScope::Vanilla` preservation).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kit_pack::saves::{SaveCause, SaveScope};
use pendulum_core::{
    ATB_MAX, BUILTIN_BATTLE_EFFECT_WGSL, BattleMode, BattlePhase, BattleState, CAP_WASM_BATTLE,
    CAP_WASM_PROGRESSION, ContentError, ContentStack, Direction, HEADLESS_POST_CRT_FALLBACK_WGSL,
    InputFrame, PROVIDER_BATTLE_DAMAGE, PROVIDER_PROGRESSION_EXP, SHADER_SLOT_BATTLE_EFFECT,
    SHADER_SLOT_POST_CRT, WorldSim, load_stack_shader_overrides, pendulum_shader_slots,
    physical_attack_raw_damage, validate_packs,
};
use serde_json::json;

struct TempPack(PathBuf);

impl TempPack {
    fn overlay(id: &str, extra_manifest: serde_json::Value, files: &[(&str, &[u8])]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pendulum-p34-{id}-{}-{nanos}", std::process::id()));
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

    fn base_root(id: &str, files: &[(&str, &[u8])]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pendulum-p34-base-{id}-{}-{nanos}",
            std::process::id()
        ));
        let manifest = json!({
            "schema_version": 1,
            "id": id,
            "name": id,
            "version": "0.1.0",
            "kind": "base",
            "game": { "pendulum": { "entry_map": "room" } }
        });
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

/// Encodes an unsigned LEB128 integer for hand-assembled binary `.wasm` modules
/// (zero `wat` crate dependency).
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

fn push_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    push_uleb(out, payload.len());
    out.extend_from_slice(payload);
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    push_uleb(out, s.len());
    out.extend_from_slice(s.as_bytes());
}

/// Builds a valid binary `.wasm` module exporting one `(i32, i32) -> i32`
/// function named `export_name` with the given instruction `body` (excluding
/// trailing `end`).
fn wasm_i32_pair_fn(export_name: &str, body: &[u8]) -> Vec<u8> {
    let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();
    // Type section: 1 type (i32, i32) -> i32
    push_section(&mut wasm, 1, &[1, 0x60, 2, 0x7f, 0x7f, 1, 0x7f]);
    // Function section: 1 func -> type 0
    push_section(&mut wasm, 3, &[1, 0]);
    // Export section: 1 func export
    let mut exp = vec![1];
    push_str(&mut exp, export_name);
    exp.push(0x00);
    exp.push(0x00);
    push_section(&mut wasm, 7, &exp);
    // Code section: 1 body
    let mut fn_body = vec![0]; // 0 local decls
    fn_body.extend_from_slice(body);
    fn_body.push(0x0b); // end
    let mut code = vec![1];
    push_uleb(&mut code, fn_body.len());
    code.extend_from_slice(&fn_body);
    push_section(&mut wasm, 10, &code);
    wasm
}

/// Builds a binary `.wasm` module importing `"pendulum"."read_context_field"`
/// `(i32) -> i32` and exporting `export_name: (i32, i32) -> i32` that returns
/// `read_context_field(0) + 100`.
fn wasm_calling_pendulum_context(export_name: &str) -> Vec<u8> {
    let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();
    // Type section: type 0 = (i32) -> i32, type 1 = (i32, i32) -> i32
    push_section(
        &mut wasm,
        1,
        &[2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 2, 0x7f, 0x7f, 1, 0x7f],
    );
    // Import section: "pendulum"."read_context_field" func type 0 (func index 0)
    let mut imp = vec![1];
    push_str(&mut imp, "pendulum");
    push_str(&mut imp, "read_context_field");
    imp.push(0x00);
    imp.push(0x00);
    push_section(&mut wasm, 2, &imp);
    // Function section: 1 defined func (func index 1) -> type 1
    push_section(&mut wasm, 3, &[1, 1]);
    // Export section: export func index 1
    let mut exp = vec![1];
    push_str(&mut exp, export_name);
    exp.push(0x00);
    exp.push(0x01);
    push_section(&mut wasm, 7, &exp);
    // Code section: i32.const 0; call 0; i32.const 100; i32.add; end
    let body = [0x41, 0x00, 0x10, 0x00, 0x41, 0xe4, 0x00, 0x6a];
    let mut fn_body = vec![0];
    fn_body.extend_from_slice(&body);
    fn_body.push(0x0b);
    let mut code = vec![1];
    push_uleb(&mut code, fn_body.len());
    code.extend_from_slice(&fn_body);
    push_section(&mut wasm, 10, &code);
    wasm
}

/// Builds a binary `.wasm` module importing forbidden WASI `"wasi_snapshot_preview1"."proc_exit"`.
fn wasm_with_wasi_import() -> Vec<u8> {
    let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();
    push_section(
        &mut wasm,
        1,
        &[2, 0x60, 1, 0x7f, 0, 0x60, 2, 0x7f, 0x7f, 1, 0x7f],
    );
    let mut imp = vec![1];
    push_str(&mut imp, "wasi_snapshot_preview1");
    push_str(&mut imp, "proc_exit");
    imp.push(0x00);
    imp.push(0x00);
    push_section(&mut wasm, 2, &imp);
    push_section(&mut wasm, 3, &[1, 1]);
    let mut exp = vec![1];
    push_str(&mut exp, "dmg");
    exp.push(0x00);
    exp.push(0x01);
    push_section(&mut wasm, 7, &exp);
    let body = [0x41, 0x01];
    let mut fn_body = vec![0];
    fn_body.extend_from_slice(&body);
    fn_body.push(0x0b);
    let mut code = vec![1];
    push_uleb(&mut code, fn_body.len());
    code.extend_from_slice(&fn_body);
    push_section(&mut wasm, 10, &code);
    wasm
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
        "p34_battle",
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
fn wasm_battle_damage_and_progression_providers_run_in_real_world_sim_and_isolate_saves() {
    // `power * 7 - defense`
    let dmg_wasm = wasm_i32_pair_fn(
        "physical_damage",
        &[0x20, 0x00, 0x41, 0x07, 0x6c, 0x20, 0x01, 0x6b],
    );
    // `level * 12`
    let prog_wasm = wasm_i32_pair_fn("exp_for_next_level", &[0x20, 0x00, 0x41, 0x0c, 0x6c]);
    let rules_json = json!({
        "wasm_providers": {
            PROVIDER_BATTLE_DAMAGE: {
                "module": "wasm/battle_dmg.wasm",
                "export": "physical_damage",
                "call_fuel": 25000
            },
            PROVIDER_PROGRESSION_EXP: {
                "module": "wasm/prog_exp.wasm",
                "export": "exp_for_next_level"
            }
        }
    });
    let mod_pack = TempPack::overlay(
        "wasm_combat",
        json!({ "capabilities": [CAP_WASM_BATTLE, CAP_WASM_PROGRESSION] }),
        &[
            ("patches/rules/wasm.json", rules_json.to_string().as_bytes()),
            ("assets/wasm/battle_dmg.wasm", &dmg_wasm),
            ("assets/wasm/prog_exp.wasm", &prog_wasm),
        ],
    );

    let report = validate_packs([sandbox_dir(), mod_pack.0.clone()]);
    assert!(report.is_ok(), "{}", report.format_human());

    let stack = ContentStack::mount([sandbox_dir(), mod_pack.0.clone()]).expect("mount wasm mod");
    // `wasm/*.wasm` is outside PRESENTATION so the overlay isolates saves.
    let save_plan = stack.save_plan();
    assert!(matches!(save_plan.scope, SaveScope::Profile { .. }));
    let (_, causes) = save_plan
        .affecting
        .iter()
        .find(|(id, _)| id.as_str() == "wasm_combat")
        .expect("wasm_combat must isolate saves");
    assert!(
        causes.iter().any(|c| matches!(c, SaveCause::Asset { target } if target.as_str() == "wasm/battle_dmg.wasm")),
        "expected SaveCause::Asset for wasm/battle_dmg.wasm, got {causes:?}"
    );

    let db = stack.load_database().expect("load db");
    let mut sim = stack
        .boot_world_sim(db.clone())
        .expect("boot sim with wasm runtime");

    // 1. Progression provider (`level * 12`) drives character_status and cumulative EXP.
    let hero_id = sim.party()[0].clone();
    let status = sim.character_status(&hero_id).expect("hero status");
    assert_eq!(status.exp_to_next, u32::from(status.level) * 12);
    let mut save = sim.to_save_data();
    {
        let vitals = save.party_vitals.get_mut(&hero_id).unwrap();
        vitals.level = 4;
        vitals.exp = 3;
    }
    sim.restore_save(&save).expect("restore level 4");
    // Levels 1->2 (12) + 2->3 (24) + 3->4 (36) + 3 = 75.
    assert_eq!(sim.character_cumulative_exp(&hero_id), Some(75));

    // 2. Battle physical attack invokes WASM `power * 7 - defense`.
    let mut battle = start_active_battle(&sim, &db);
    let hero_pow = battle.party[0].power;
    let enemy_def = battle.enemies[0].defense;
    let expected = (i32::from(hero_pow) * 7 - i32::from(enemy_def)).max(1) as u32;
    assert_ne!(expected, physical_attack_raw_damage(hero_pow, enemy_def));
    battle.enemies[0].hp = 999;
    battle.enemies[0].max_hp = 999;
    battle.enemies[0].evade = 0;
    battle.party[0].crit_rate = 0;
    battle.party[0].atb = ATB_MAX;
    battle.enemies[0].atb = 0;
    let mut inv = BTreeMap::new();
    let mut sfx = Vec::new();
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
    assert_eq!(999 - battle.enemies[0].hp, expected);
    assert!(sim.mod_runtime().unwrap().wasm_notices().is_empty());

    // 3. WASM provider calling `"pendulum"."read_context_field"` works cleanly.
    let ctx_wasm = wasm_calling_pendulum_context("ctx_dmg");
    let ctx_rules = json!({
        "wasm_providers": {
            PROVIDER_BATTLE_DAMAGE: {
                "module": "wasm/ctx_dmg.wasm",
                "export": "ctx_dmg"
            }
        }
    });
    let ctx_pack = TempPack::overlay(
        "wasm_ctx",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            ("patches/rules/ctx.json", ctx_rules.to_string().as_bytes()),
            ("assets/wasm/ctx_dmg.wasm", &ctx_wasm),
        ],
    );
    let ctx_stack = ContentStack::mount([sandbox_dir(), ctx_pack.0.clone()]).expect("mount ctx");
    let ctx_db = ctx_stack.load_database().expect("load ctx db");
    let ctx_sim = ctx_stack.boot_world_sim(ctx_db).expect("boot ctx sim");
    assert_eq!(
        ctx_sim.mod_runtime().unwrap().battle_damage_override(15, 4),
        Some(115)
    );
}

#[test]
fn wasm_infinite_loop_exhausts_fuel_poisons_records_notice_and_falls_back_to_vanilla() {
    // `loop br 0 end i32.const 1`
    let loop_wasm = wasm_i32_pair_fn("hang", &[0x03, 0x40, 0x0c, 0x00, 0x0b, 0x41, 0x01]);
    let rules_json = json!({
        "wasm_providers": {
            PROVIDER_BATTLE_DAMAGE: {
                "module": "wasm/hang.wasm",
                "export": "hang",
                "call_fuel": 500
            }
        }
    });
    let hang_pack = TempPack::overlay(
        "wasm_hang",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            ("patches/rules/hang.json", rules_json.to_string().as_bytes()),
            ("assets/wasm/hang.wasm", &loop_wasm),
        ],
    );

    let stack = ContentStack::mount([sandbox_dir(), hang_pack.0.clone()]).expect("mount hang");
    let db = stack.load_database().expect("valid module compiles");
    let mut sim = stack.boot_world_sim(db.clone()).expect("boot sim");

    let mut battle = start_active_battle(&sim, &db);
    let hero_pow = battle.party[0].power;
    let enemy_def = battle.enemies[0].defense;
    let expected_vanilla = physical_attack_raw_damage(hero_pow, enemy_def);
    battle.enemies[0].hp = 500;
    battle.enemies[0].max_hp = 500;
    battle.enemies[0].evade = 0;
    battle.party[0].crit_rate = 0;
    battle.party[0].atb = ATB_MAX;
    battle.enemies[0].atb = 0;
    let mut inv = BTreeMap::new();
    let mut sfx = Vec::new();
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

    // Attack completed promptly using vanilla fallback damage!
    assert_eq!(500 - battle.enemies[0].hp, expected_vanilla);
    let notices = sim.mod_runtime().unwrap().wasm_notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("wasm_hang"), "{notices:?}");
    assert!(notices[0].contains(PROVIDER_BATTLE_DAMAGE), "{notices:?}");

    // Subsequent calls remain poisoned/disabled without duplicating notices.
    assert_eq!(
        sim.mod_runtime().unwrap().battle_damage_override(20, 5),
        None
    );
    assert_eq!(sim.mod_runtime().unwrap().wasm_notices().len(), 1);
}

#[test]
fn wasm_security_enforces_capabilities_asset_binding_single_owner_conflicts_and_policy() {
    let valid_wasm = wasm_i32_pair_fn("dmg", &[0x20, 0x00, 0x41, 0x04, 0x6c]);
    let valid_wasm_2 = wasm_i32_pair_fn("dmg", &[0x20, 0x00, 0x41, 0x05, 0x6c]);
    let rules_a = json!({
        "wasm_providers": {
            PROVIDER_BATTLE_DAMAGE: {
                "module": "wasm/dmg.wasm",
                "export": "dmg"
            }
        }
    });

    // 1. Missing `wasm_battle` capability is rejected fail-closed.
    let unauth = TempPack::overlay(
        "wasm_unauth",
        json!({}),
        &[
            ("patches/rules/a.json", rules_a.to_string().as_bytes()),
            ("assets/wasm/dmg.wasm", &valid_wasm),
        ],
    );
    let report = validate_packs([sandbox_dir(), unauth.0.clone()]);
    assert!(!report.is_ok());
    assert!(report.diagnostics.iter().any(|d| d.code == "vfs.wasm"));
    assert!(matches!(
        ContentStack::mount([sandbox_dir(), unauth.0.clone()])
            .unwrap()
            .load_database(),
        Err(ContentError::Wasm { .. })
    ));

    // 2. Cross-pack `.wasm` asset hijack (Overlay B shadows Overlay A's `wasm/dmg.wasm`) is rejected!
    let owner_a = TempPack::overlay(
        "wasm_owner_a",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            ("patches/rules/a.json", rules_a.to_string().as_bytes()),
            ("assets/wasm/dmg.wasm", &valid_wasm),
        ],
    );
    let hijacker = TempPack::overlay(
        "wasm_hijacker",
        json!({
            "requires": { "sandbox": "*", "wasm_owner_a": "*" },
            "load_after": ["wasm_owner_a"]
        }),
        &[("assets/wasm/dmg.wasm", &valid_wasm_2)],
    );
    let hijack_report = validate_packs([sandbox_dir(), owner_a.0.clone(), hijacker.0.clone()]);
    assert!(!hijack_report.is_ok());
    assert!(
        hijack_report
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.wasm" && d.message.contains("hijack")),
        "{:?}",
        hijack_report.diagnostics
    );

    // 3. Split-ownership field hijack (Overlay B patches only `export` of A's WASM provider) is rejected!
    let split_patch = json!({
        "wasm_providers": {
            PROVIDER_BATTLE_DAMAGE: { "export": "other_fn" }
        }
    });
    let field_hijacker = TempPack::overlay(
        "wasm_field_hijacker",
        json!({
            "requires": { "sandbox": "*", "wasm_owner_a": "*" },
            "load_after": ["wasm_owner_a"],
            "capabilities": [CAP_WASM_BATTLE]
        }),
        &[("patches/rules/a.json", split_patch.to_string().as_bytes())],
    );
    let split_report = validate_packs([sandbox_dir(), owner_a.0.clone(), field_hijacker.0.clone()]);
    assert!(!split_report.is_ok());
    assert!(
        split_report
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.wasm" && d.message.contains("split-layer")),
        "{:?}",
        split_report.diagnostics
    );

    // 4. Unordered conflict between two overlays claiming `battle.damage_model` fails; `load_after` wins.
    let rules_b = json!({
        "wasm_providers": {
            PROVIDER_BATTLE_DAMAGE: {
                "module": "wasm/dmg_b.wasm",
                "export": "dmg"
            }
        }
    });
    let unordered_b = TempPack::overlay(
        "wasm_b_unordered",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            ("patches/rules/b.json", rules_b.to_string().as_bytes()),
            ("assets/wasm/dmg_b.wasm", &valid_wasm_2),
        ],
    );
    let conflict_report = validate_packs([sandbox_dir(), owner_a.0.clone(), unordered_b.0.clone()]);
    assert!(!conflict_report.is_ok());
    assert!(
        conflict_report
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.conflict"),
        "{:?}",
        conflict_report.diagnostics
    );

    let ordered_b = TempPack::overlay(
        "wasm_b_ordered",
        json!({
            "load_after": ["wasm_owner_a"],
            "capabilities": [CAP_WASM_BATTLE]
        }),
        &[
            ("patches/rules/b.json", rules_b.to_string().as_bytes()),
            ("assets/wasm/dmg_b.wasm", &valid_wasm_2),
        ],
    );
    let ordered_stack =
        ContentStack::mount([sandbox_dir(), owner_a.0.clone(), ordered_b.0.clone()])
            .expect("mount ordered wasm");
    let ordered_db = ordered_stack.load_database().expect("load ordered wasm");
    let ordered_sim = ordered_stack.boot_world_sim(ordered_db).expect("boot");
    assert_eq!(
        ordered_sim
            .mod_runtime()
            .unwrap()
            .battle_damage_override(10, 0),
        Some(50) // ordered_b: power * 5
    );

    // 5. Floating-point instructions and WASI imports are rejected by deterministic WasmPolicy.
    let float_wasm = wasm_i32_pair_fn("dmg", &[0x43, 0x00, 0x00, 0x80, 0x3f, 0x1a, 0x41, 0x01]);
    let float_pack = TempPack::overlay(
        "wasm_float",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            ("patches/rules/f.json", rules_a.to_string().as_bytes()),
            ("assets/wasm/dmg.wasm", &float_wasm),
        ],
    );
    assert!(!validate_packs([sandbox_dir(), float_pack.0.clone()]).is_ok());

    let wasi_pack = TempPack::overlay(
        "wasm_wasi",
        json!({ "capabilities": [CAP_WASM_BATTLE] }),
        &[
            ("patches/rules/w.json", rules_a.to_string().as_bytes()),
            ("assets/wasm/dmg.wasm", &wasm_with_wasi_import()),
        ],
    );
    assert!(!validate_packs([sandbox_dir(), wasi_pack.0.clone()]).is_ok());
}

#[test]
fn presentation_themes_audio_cues_and_shaders_preserve_vanilla_saves_and_validate_fail_closed() {
    let base = TempPack::base_root(
        "mini_base",
        &[("audio/sfx/fallback_beep.wav", b"RIFFfakewav")],
    );
    let theme_json = json!({
        "colors": {
            "panel.inner_bg": "#112233",
            "text.header": "#ffdd88ff"
        },
        "spacing": { "panel.padding": 12 },
        "borders": { "panel.frame": 3 },
        "fonts": { "body": "fonts/retro_alt" }
    });
    let cues_json = json!({
        "cues": {
            "sfx.confirm": {
                "bus": "ui",
                "asset_stem": "audio/sfx/custom_confirm",
                "volume_pct": 90,
                "pitch_cents": 25,
                "fallback_stem": "audio/sfx/fallback_beep"
            },
            "sfx.fallback_only": {
                "bus": "sfx",
                "asset_stem": "audio/sfx/missing_primary",
                "fallback_stem": "audio/sfx/fallback_beep"
            }
        }
    });
    let valid_shader =
        "@fragment fn fs_main(@location(0) c: vec4<f32>) -> @location(0) vec4<f32> { return c; }";
    let art_overlay = TempPack::overlay(
        "pure_presentation",
        json!({ "requires": { "mini_base": "*" } }),
        &[
            (
                "patches/themes/night.json",
                theme_json.to_string().as_bytes(),
            ),
            (
                "patches/audio_cues/ui.json",
                cues_json.to_string().as_bytes(),
            ),
            ("assets/shaders/battle.effect.wgsl", valid_shader.as_bytes()),
            ("assets/audio/sfx/custom_confirm.wav", b"RIFFwav"),
            ("assets/audio/sfx/custom_confirm.ogg", b"OggSogg"),
        ],
    );

    let report = validate_packs([base.0.clone(), art_overlay.0.clone()]);
    assert!(report.is_ok(), "{}", report.format_human());

    let stack = ContentStack::mount([base.0.clone(), art_overlay.0.clone()]).expect("mount");
    // Pure theme + audio_cues + shader + audio overlay preserves SaveScope::Vanilla!
    let save_plan = stack.save_plan();
    assert_eq!(save_plan.scope, SaveScope::Vanilla, "{save_plan:?}");
    assert_eq!(save_plan.art_only.len(), 1);
    assert_eq!(save_plan.art_only[0].as_str(), "pure_presentation");

    let db = stack.load_database().expect("load db");
    assert_eq!(
        db.presentation
            .theme
            .color("panel.inner_bg")
            .unwrap()
            .to_hex(),
        "#112233"
    );
    assert_eq!(db.presentation.theme.spacing("panel.padding"), Some(12));

    // Audio cue resolution picks `.ogg` ahead of `.wav` on the winning layer and
    // falls back cleanly to `fallback_stem` when primary is absent.
    let resolved = db
        .presentation
        .resolve_audio_cue("sfx.confirm", stack.content())
        .expect("resolve sfx.confirm");
    assert_eq!(resolved.asset_path.as_str(), "audio/sfx/custom_confirm.ogg");
    assert!(!resolved.used_fallback);
    assert_eq!(resolved.volume_pct, 90);
    assert_eq!(resolved.pitch_cents, 25);

    let fallback = db
        .presentation
        .resolve_audio_cue("sfx.fallback_only", stack.content())
        .expect("resolve fallback cue");
    assert_eq!(fallback.asset_path.as_str(), "audio/sfx/fallback_beep.wav");
    assert!(fallback.used_fallback);

    // Shader registry activates valid battle.effect.wgsl and falls back fail-closed on bad post.crt.wgsl.
    let bad_shader_overlay = TempPack::overlay(
        "bad_shader",
        json!({ "requires": { "mini_base": "*" } }),
        &[(
            "assets/shaders/post.crt.wgsl",
            b"var<storage, read_write> evil: array<u32>; @fragment fn fragment() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }",
        )],
    );
    let bad_shader_report = validate_packs([
        base.0.clone(),
        art_overlay.0.clone(),
        bad_shader_overlay.0.clone(),
    ]);
    // Bad shader emits a vfs.shader warning (strict mode fails, normal mount falls back fail-closed).
    assert!(
        bad_shader_report
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.shader"),
        "{:?}",
        bad_shader_report.diagnostics
    );
    let bad_stack = ContentStack::mount([
        base.0.clone(),
        art_overlay.0.clone(),
        bad_shader_overlay.0.clone(),
    ])
    .expect("mount");
    let shader_outcome = load_stack_shader_overrides(
        bad_stack.content(),
        pendulum_shader_slots(HEADLESS_POST_CRT_FALLBACK_WGSL),
    );
    let shader_reg = &shader_outcome.registry;
    assert_eq!(
        shader_reg.resolve(SHADER_SLOT_BATTLE_EFFECT).unwrap().wgsl,
        valid_shader
    );
    let post_resolved = shader_reg.resolve(SHADER_SLOT_POST_CRT).unwrap();
    assert_eq!(post_resolved.wgsl, HEADLESS_POST_CRT_FALLBACK_WGSL);
    assert!(post_resolved.used_fallback);
    assert_eq!(shader_reg.diagnostics().len(), 1);
    assert_ne!(BUILTIN_BATTLE_EFFECT_WGSL, valid_shader);

    // Invalid hex color in theme fails closed in validate_packs and load_database.
    let bad_theme = TempPack::overlay(
        "bad_theme",
        json!({ "requires": { "mini_base": "*" } }),
        &[(
            "patches/themes/broken.json",
            json!({ "colors": { "panel.bg": "not-a-hex" } })
                .to_string()
                .as_bytes(),
        )],
    );
    let bad_theme_report = validate_packs([base.0.clone(), bad_theme.0.clone()]);
    assert!(!bad_theme_report.is_ok());
    assert!(
        bad_theme_report
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.theme"),
        "{:?}",
        bad_theme_report.diagnostics
    );

    // Unordered theme token conflict fails with `vfs.conflict`.
    let conflict_theme = TempPack::overlay(
        "conflict_theme",
        json!({ "requires": { "mini_base": "*" } }),
        &[(
            "patches/themes/other.json",
            json!({ "colors": { "panel.inner_bg": "#445566" } })
                .to_string()
                .as_bytes(),
        )],
    );
    let conflict_report = validate_packs([
        base.0.clone(),
        art_overlay.0.clone(),
        conflict_theme.0.clone(),
    ]);
    assert!(!conflict_report.is_ok());
    assert!(
        conflict_report
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.conflict"),
        "{:?}",
        conflict_report.diagnostics
    );
}
