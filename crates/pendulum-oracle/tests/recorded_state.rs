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
