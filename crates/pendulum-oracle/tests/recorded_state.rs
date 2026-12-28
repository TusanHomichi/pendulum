use pendulum_oracle::{
    CheckpointTolerance, build_parity_world_sim, checkpoint_from_save_data,
    checkpoint_from_world_sim,
};
use pendulum_schema::{ItemDef, ItemKind};

#[test]
fn native_zero_story_and_absent_vitals_are_distinct() {
    let (sim, _) = build_parity_world_sim();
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
    let (sim, _) = build_parity_world_sim();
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
    let (sim, _) = build_parity_world_sim();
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

    let (mut sim, _) = build_parity_world_sim();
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
    let (mut overflow_sim, _) = build_parity_world_sim();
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
