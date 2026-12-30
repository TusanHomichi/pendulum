use pendulum_oracle::{
    CheckpointTolerance, build_synthetic_world_sim, checkpoint_from_save_data,
    checkpoint_from_world_sim,
};
use pendulum_schema::{ItemDef, ItemKind};

#[test]
fn native_zero_story_and_absent_vitals_are_distinct() {
    let (sim, _) = build_synthetic_world_sim();
    let mut save = sim.to_save_data();
    assert_eq!(
        checkpoint_from_world_sim("a", &sim),
        checkpoint_from_save_data("a", &save, sim.db())
    );
    save.vars.remove("rom_7f0000");
    let state = checkpoint_from_save_data("a", &save, sim.db());
    assert_eq!(state.storyline, Some(0));
    assert!(state.characters.contains_key("pc_0"));
    save.party_vitals.clear();
    let state = checkpoint_from_save_data("b", &save, sim.db());
    assert!(!state.characters.contains_key("pc_0"));
}

#[test]
fn character_records_compare_base_stats_at_the_saved_level() {
    let (sim, _) = build_synthetic_world_sim();
    let mut db = sim.db().clone();
    db.items.insert(
        "test".into(),
        ItemDef {
            kind: ItemKind::Weapon,
            power: 50,
            ..Default::default()
        },
    );
    let mut save = sim.to_save_data();
    save.party_vitals.get_mut("pc_0").unwrap().level = 4;
    save.equipment.clear();
    let bare = checkpoint_from_save_data("a", &save, &db);
    save.equipment.entry("pc_0".into()).or_default().weapon = Some("test".into());
    let equipped = checkpoint_from_save_data("a", &save, &db);
    assert_eq!(equipped.characters["pc_0"].level, Some(4));
    assert_eq!(bare, equipped);
}

#[test]
fn default_comparison_is_exact() {
    assert_eq!(
        CheckpointTolerance::default(),
        CheckpointTolerance {
            max_stat_delta: 0,
            check_gold: true,
            check_party: true,
            check_story_flags: true
        }
    );
}

#[test]
fn checkpoint_experience_counts_completed_levels_and_current_progress() {
    let (sim, _) = build_synthetic_world_sim();
    let mut db = sim.db().clone();
    db.characters.get_mut("pc_0").unwrap().exp_to_next = vec![10, 25, 45];
    let mut save = sim.to_save_data();
    for (level, progress, total) in [(1, 0, 0), (2, 0, 10), (3, 7, 42), (4, 0, 80)] {
        let vitals = save.party_vitals.get_mut("pc_0").unwrap();
        vitals.level = level;
        vitals.exp = progress;
        let snapshot = checkpoint_from_save_data("native", &save, &db);
        assert_eq!(snapshot.characters["pc_0"].exp, Some(total));
        assert_eq!(save.party_vitals["pc_0"].exp, progress);
    }
}

#[test]
fn live_checkpoint_honors_attached_progression_provider() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use kit_pack::manifest::PackId;
    use kit_runtime::{CapabilitySet, PackOrderGraph, ProviderSlotId, ProviderSource};
    use pendulum_core::{
        CAP_SIM_PROGRESSION, PROVIDER_PROGRESSION, PendulumModRuntime, PendulumProvider,
    };

    let (mut sim, _) = build_synthetic_world_sim();
    let mut save = sim.to_save_data();
    {
        let vitals = save.party_vitals.get_mut("pc_0").unwrap();
        vitals.level = 4;
        vitals.exp = 5;
    }
    sim.restore_save(&save).expect("restore level 4");

    let pack_a = PackId::new("mod_a").unwrap();
    let order =
        PackOrderGraph::from_layers(vec![PackId::new("base").unwrap(), pack_a.clone()], &[])
            .expect("order");
    let mut caps = CapabilitySet::new();
    caps.insert(CAP_SIM_PROGRESSION);
    let mut grants = BTreeMap::new();
    grants.insert(pack_a.clone(), caps);
    let mut runtime = PendulumModRuntime::from_order_and_grants(order, grants);
    runtime
        .install_providers([(
            ProviderSlotId::new(PROVIDER_PROGRESSION).unwrap(),
            ProviderSource {
                layer: 1,
                pack: pack_a,
                provider_id: "ten_per_level".to_owned(),
            },
            PendulumProvider::Progression(Arc::new(|lvl, _| u32::from(lvl) * 10)),
        )])
        .expect("install progression provider");
    sim.attach_mod_runtime(runtime);

    // Levels 1->2 (10) + 2->3 (20) + 3->4 (30) + 5 current EXP = 65.
    let live = checkpoint_from_world_sim("live", &sim);
    assert_eq!(live.characters["pc_0"].exp, Some(65));

    // When the attached progression provider overflows `u32`, live checkpoint
    // surfaces `None` explicitly instead of falling back to the unoverridden curve.
    let (mut overflow_sim, _) = build_synthetic_world_sim();
    overflow_sim.restore_save(&save).expect("restore level 4");
    let pack_b = PackId::new("mod_b").unwrap();
    let order_b =
        PackOrderGraph::from_layers(vec![PackId::new("base").unwrap(), pack_b.clone()], &[])
            .expect("order");
    let mut caps_b = CapabilitySet::new();
    caps_b.insert(CAP_SIM_PROGRESSION);
    let mut grants_b = BTreeMap::new();
    grants_b.insert(pack_b.clone(), caps_b);
    let mut overflow_rt = PendulumModRuntime::from_order_and_grants(order_b, grants_b);
    overflow_rt
        .install_providers([(
            ProviderSlotId::new(PROVIDER_PROGRESSION).unwrap(),
            ProviderSource {
                layer: 1,
                pack: pack_b,
                provider_id: "overflow_curve".to_owned(),
            },
            PendulumProvider::Progression(Arc::new(|_, _| u32::MAX)),
        )])
        .expect("install overflowing progression provider");
    overflow_sim.attach_mod_runtime(overflow_rt);
    let overflow_live = checkpoint_from_world_sim("overflow", &overflow_sim);
    assert_eq!(overflow_live.characters["pc_0"].exp, None);
}

#[test]
fn live_checkpoint_honors_wasm_progression_provider() {
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use pendulum_core::{CAP_WASM_PROGRESSION, ContentStack, PROVIDER_PROGRESSION_EXP};

    // Binary WASM module exporting `exp_for_next_level(level: i32, _table: i32) -> i32` = `level * 15`.
    let wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic + version
        0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f, // type 0: (i32, i32) -> i32
        0x03, 0x02, 0x01, 0x00, // func 0 -> type 0
        0x07, 0x16, 0x01, 0x12, // export "exp_for_next_level"
        b'e', b'x', b'p', b'_', b'f', b'o', b'r', b'_', b'n', b'e', b'x', b't', b'_', b'l', b'e',
        b'v', b'e', b'l', 0x00, 0x00, // func 0
        0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x41, 0x0f, 0x6c,
        0x0b, // local.get 0; i32.const 15; i32.mul; end
    ];

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "pendulum-oracle-wasm-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(dir.join("patches/rules")).unwrap();
    fs::create_dir_all(dir.join("assets/wasm")).unwrap();
    fs::write(
        dir.join("mod.json"),
        serde_json::json!({
            "schema_version": 1,
            "id": "oracle_wasm_prog",
            "name": "Oracle WASM Progression",
            "version": "0.1.0",
            "kind": "overlay",
            "requires": { "sandbox": "*" },
            "capabilities": [CAP_WASM_PROGRESSION]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("patches/rules/prog.json"),
        serde_json::json!({
            "wasm_providers": {
                PROVIDER_PROGRESSION_EXP: {
                    "module": "wasm/prog.wasm",
                    "export": "exp_for_next_level"
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(dir.join("assets/wasm/prog.wasm"), wasm).unwrap();

    let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
    let stack = ContentStack::mount([sandbox, dir.clone()]).expect("mount");
    let db = stack.load_database().expect("load db");
    let mut sim = stack.boot_world_sim(db).expect("boot sim with wasm");
    let hero_id = sim.party()[0].clone();
    let mut save = sim.to_save_data();
    {
        let vitals = save.party_vitals.get_mut(&hero_id).unwrap();
        vitals.level = 4;
        vitals.exp = 5;
    }
    sim.restore_save(&save).expect("restore level 4");

    // Levels 1->2 (15) + 2->3 (30) + 3->4 (45) + 5 current = 95.
    let live = checkpoint_from_world_sim("wasm_live", &sim);
    assert_eq!(live.characters[&hero_id].exp, Some(95));

    let _ = fs::remove_dir_all(&dir);
}
