use std::path::Path;

use pendulum_core::{ContentStack, GameDatabase, InputFrame, ScriptProgram, WorldSim};
use pendulum_schema::{MapExit, MapSpawn, SpawnAnchor};

fn sandbox() -> GameDatabase {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
    ContentStack::mount([path])
        .unwrap()
        .load_database()
        .unwrap()
}

#[test]
fn camera_scroll_uses_the_logical_frame_origin_and_pan_keeps_its_tile_focus() {
    let mut db = sandbox();
    let map = db.entry_map.clone();
    let script = db.maps[&map].script.clone().unwrap();
    db.maps.get_mut(&map).unwrap().tile_size = 8;
    let program = ScriptProgram::parse(&format!(
        r#"
handler init("{map}") {{
  camera_pan(2, 4, 0)
  camera_scroll(2, 4, 2)
  set_flag("settled", true)
}}
"#
    ))
    .unwrap();
    db.scripts.insert(script, program);
    let mut sim = WorldSim::new(db).unwrap();
    let focus = |sim: &WorldSim| {
        let camera = sim.camera_override().unwrap();
        (camera.x_px, camera.y_px)
    };
    assert_eq!(focus(&sim), (20.0, 36.0));
    sim.tick(InputFrame::default());
    assert_eq!(focus(&sim), (82.0, 90.0));
    assert!(!sim.flag("settled"));
    sim.tick(InputFrame::default());
    // The top-left is (16, 32) in pixels. The fixed 256x224 frame
    // places its centre at (144, 144), independent of the client viewport.
    assert_eq!(focus(&sim), (144.0, 144.0));
    assert!(sim.flag("settled"));
}

#[test]
fn new_game_runs_before_init_and_never_repeats_on_return_or_restore() {
    let mut db = sandbox();
    let map = db.entry_map.clone();
    let script = db.maps[&map].script.clone().unwrap();
    let program = ScriptProgram::parse(&format!(
        r#"
handler init("{map}") {{
  if has_gold(17) {{
    add_var("visits", 1)
  }}
}}
handler new_game("{map}") {{
  give_gold(17)
  play_music("opening_only")
  set_var("visits", 4)
}}
"#
    ))
    .unwrap();
    db.scripts.insert(script, program);
    let mut sim = WorldSim::new(db.clone()).unwrap();
    assert_eq!(sim.active_music(), Some("opening_only"));
    assert_eq!(sim.gold(), 17);
    assert_eq!(sim.to_save_data().vars["visits"], 5);
    sim.enter_map(&map, None).unwrap();
    let save = sim.to_save_data();
    assert_eq!(save.gold, 17);
    assert_eq!(save.vars["visits"], 6);
    let mut loaded = WorldSim::new(db).unwrap();
    loaded.restore_save(&save).unwrap();
    assert_eq!(loaded.gold(), 17);
    assert_eq!(loaded.var("visits"), 6);
    assert_eq!(loaded.active_music(), loaded.current_map().music.as_deref());
}

#[test]
fn enter_row_needs_a_player_crossing_and_preserves_a_one_time_guard() {
    let mut db = sandbox();
    let id = db.entry_map.clone();
    let map = db.maps.get_mut(&id).unwrap();
    map.actors.clear();
    map.exits.clear();
    map.collision.fill(false);
    map.spawns[0].tile_x = 2;
    map.spawns[0].tile_y = 2;
    db.entry_spawn = Some(map.spawns[0].id.clone());
    let program = ScriptProgram::parse(&format!(
        r#"
handler enter_row("{id}", 3) {{
  add_var("crossings", 1)
  if not flag("met") {{
    give_gold(9)
    set_flag("met", true)
  }}
}}
"#
    ))
    .unwrap();
    db.scripts.insert(map.script.clone().unwrap(), program);
    let mut sim = WorldSim::new(db).unwrap();
    let down = InputFrame {
        move_y: 1,
        ..InputFrame::default()
    };
    sim.tick(InputFrame::default());
    assert_eq!(sim.gold(), 0);
    for _ in 0..32 {
        sim.tick(down);
        if sim.flag("met") {
            break;
        }
    }
    assert_eq!(sim.gold(), 9);
    sim.tick(down);
    assert_eq!(sim.var("crossings"), 1);
    for _ in 0..4 {
        sim.tick(InputFrame {
            move_y: -1,
            ..Default::default()
        });
    }
    for _ in 0..4 {
        sim.tick(down);
    }
    assert_eq!(sim.var("crossings"), 2);
    assert_eq!(sim.gold(), 9);
}

#[test]
fn same_map_row_warp_consumes_the_crossing_input() {
    let mut db = sandbox();
    let id = db.entry_map.clone();
    let map = db.maps.get_mut(&id).unwrap();
    map.actors.clear();
    map.collision.fill(false);
    map.spawns = [("start", 2), ("landing", 5)]
        .map(|(name, y)| MapSpawn {
            id: name.into(),
            tile_x: 2,
            tile_y: y,
            facing: "down".into(),
            anchor: SpawnAnchor::Center,
        })
        .to_vec();
    db.entry_spawn = Some("start".into());
    map.exits = vec![MapExit {
        id: "return".into(),
        tile_x: 2,
        tile_y: 5,
        width: 1,
        height: 1,
        target_map: id.clone(),
        target_spawn: "start".into(),
    }];
    let program = ScriptProgram::parse(&format!(
        r#"
handler enter_row("{id}", 3) {{
  warp("{id}", "landing")
}}
"#
    ))
    .unwrap();
    db.scripts.insert(map.script.clone().unwrap(), program);
    let tile = f32::from(map.tile_size);
    let mut sim = WorldSim::new(db).unwrap();
    let start = sim.player_pos_px();
    for _ in 0..32 {
        sim.tick(InputFrame {
            move_y: 1,
            confirm_pressed: true,
            ..Default::default()
        });
        if sim.player_pos_px().1 >= 5.0 * tile {
            break;
        }
    }
    assert!(sim.player_pos_px().1 >= 5.0 * tile);
    sim.tick(InputFrame::default());
    sim.tick(InputFrame {
        confirm_pressed: true,
        ..Default::default()
    });
    assert_eq!(sim.player_pos_px(), start);
}

#[test]
fn new_game_plus_resets_to_initial_story_without_adding_the_opening_wallet() {
    let mut db = sandbox();
    let map = db.entry_map.clone();
    let script = db.maps[&map].script.clone().unwrap();
    db.scripts.insert(
        script,
        ScriptProgram::parse(&format!(
            r#"
handler new_game("{map}") {{
  set_var("rom_7f0000", 8)
  set_flag("rom_7f0012_b3", true)
  give_gold(17)
}}
"#
        ))
        .unwrap(),
    );
    let mut sim = WorldSim::new(db).unwrap();
    let mut clear = sim.to_save_data();
    clear.clear_count = 1;
    clear.gold = 99;
    clear.vars.insert("rom_7f0000".into(), 64);
    clear.vars.insert("late".into(), 7);
    clear.flags.remove("rom_7f0012_b3");
    clear.vars.remove("rom_7f0012");
    sim.restore_save(&clear).unwrap();
    let fresh = sim.create_new_game_plus_save(&clear).unwrap();
    assert_eq!(fresh.vars.get("rom_7f0000"), Some(&8));
    assert_eq!(fresh.gold, 99);
    sim.start_new_game_plus().unwrap();
    assert!(sim.flag("rom_7f0012_b3"));
    assert_eq!(sim.var("rom_7f0000"), 8);
    assert_eq!(sim.var("late"), 0);
    assert_eq!(sim.gold(), 99);
}

#[test]
fn row_events_ignore_spawn_and_scripted_motion_then_block_on_dialogue() {
    let mut db = sandbox();
    let map = db.maps.get_mut(&db.entry_map).unwrap();
    map.actors.clear();
    map.exits.clear();
    map.collision.fill(false);
    map.spawns[0].tile_x = 2;
    map.spawns[0].tile_y = 2;
    db.entry_spawn = Some(map.spawns[0].id.clone());
    db.scripts.insert(
        map.script.clone().unwrap(),
        ScriptProgram::parse(&format!(
            r#"
handler init("{id}") {{
  move_player(2, 3)
}}
handler enter_row("{id}", 2) {{
  add_var("spawns", 1)
}}
handler enter_row("{id}", 3) {{
  add_var("scripted", 1)
}}
handler enter_row("{id}", 4) {{
  say("arrival")
  set_var("answered", 1)
}}
"#,
            id = map.id
        ))
        .unwrap(),
    );
    let mut sim = WorldSim::new(db).unwrap();
    for _ in 0..64 {
        if !sim.is_script_busy() {
            break;
        }
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.var("spawns"), 0);
    assert_eq!(sim.var("scripted"), 0);
    for _ in 0..32 {
        sim.tick(InputFrame {
            move_y: 1,
            confirm_pressed: true,
            ..Default::default()
        });
        if sim.active_dialogue().is_some() {
            break;
        }
    }
    assert!(sim.active_dialogue().is_some());
    assert_eq!(sim.var("answered"), 0);
    sim.tick(InputFrame {
        confirm_pressed: true,
        ..Default::default()
    });
    assert_eq!(sim.var("answered"), 1);
}

#[test]
fn starting_records_survive_recruitment_and_save_restore_without_joining_early() {
    let mut db = sandbox();
    let recruit = "hero.warden";
    let def = db.characters.get_mut(recruit).unwrap();
    def.level = 4;
    def.exp_to_next = vec![10, 25, 45, 70];
    let map = db.entry_map.clone();
    let script = db.maps[&map].script.clone().unwrap();
    db.scripts.insert(
        script,
        ScriptProgram::parse(&format!(
            r#"
handler init("{map}") {{
  if flag("join") {{
    add_party("{recruit}")
  }}
}}
"#
        ))
        .unwrap(),
    );

    let sim = WorldSim::new(db.clone()).unwrap();
    assert_eq!(sim.party(), ["hero.traveler"]);
    assert_eq!(sim.roster(), sim.party());
    let mut save = sim.to_save_data();
    assert!(save.party_vitals.contains_key("hero.traveler"));
    assert_eq!(save.party_vitals.len(), db.characters.len());
    assert!(!save.equipment.contains_key(recruit));
    let initial = save.party_vitals[recruit].clone();
    assert_eq!((initial.level, initial.exp), (4, 0));
    assert_eq!((initial.hp, initial.mp), (initial.max_hp, initial.max_mp));

    // Older saves only included recruited members.
    let mut loaded = WorldSim::new(db.clone()).unwrap();
    save.party_vitals.remove(recruit);
    loaded.restore_save(&save).unwrap();
    assert_eq!(loaded.party_vitals(recruit), Some(&initial));
    assert_eq!(loaded.roster(), sim.roster());

    let mut save = loaded.to_save_data();
    let mut progressed = initial;
    progressed.exp = 7;
    progressed.hp -= 1;
    save.party_vitals.insert(recruit.into(), progressed.clone());
    save.flags.insert("join".into(), true);
    loaded.restore_save(&save).unwrap();
    assert_eq!(
        loaded.portable_save_data().party_vitals[recruit],
        progressed
    );
    loaded.enter_map(&map, None).unwrap();
    assert_eq!(loaded.party(), ["hero.traveler", recruit]);
    assert_eq!(loaded.party_vitals(recruit), Some(&progressed));
    let bytes = serde_json::to_vec(&loaded.portable_save_data()).unwrap();
    let mut restored = WorldSim::new(db).unwrap();
    restored
        .restore_save(&serde_json::from_slice(&bytes).unwrap())
        .unwrap();
    assert_eq!(restored.party(), loaded.party());
    assert_eq!(restored.roster(), loaded.roster());
    assert_eq!(
        restored.to_save_data().party_vitals,
        loaded.to_save_data().party_vitals
    );
}

const BEETLE: &str = "enemy.clockwork_beetle";
const NODE: &str = "enemy.sentinel_node";

fn field_battle(candidates: &[(i16, i16, bool, &str, u8)]) -> WorldSim {
    field_battle_result(candidates, false)
}

fn field_battle_result(candidates: &[(i16, i16, bool, &str, u8)], report: bool) -> WorldSim {
    let mut db = sandbox();
    db.enemies.get_mut(BEETLE).unwrap().stats.hp = 1;
    let map = db.maps.get_mut(&db.entry_map).unwrap();
    let template = map.actors[0].clone();
    map.actors.clear();
    map.tile_size = 8;
    let mut script = format!(
        "handler init(\"{}\") {{\n  camera_scroll(2, 2, 0)\n",
        map.id
    );
    let mut battle = String::from("  start_field_battle(\"group\"");
    for (i, &(dx, dy, visible, enemy, slot)) in candidates.iter().enumerate() {
        let id = format!("actor_{i}");
        map.actors.push(pendulum_schema::ActorSpawn {
            id: id.clone(),
            tile_x: (2 + 2 * dx) as u16,
            tile_y: (2 + 2 * dy) as u16,
            ..template.clone()
        });
        if !visible {
            script.push_str(&format!("  set_actor_visible(\"{id}\", false)\n"));
        }
        battle.push_str(&format!(", \"{id}\", \"{enemy}\", {slot}"));
    }
    script.push_str("  set_var(\"rom_7f0123\", 129)\n");
    if report {
        battle.push_str(", removed_slots=\"rom_7f0123\"");
    }
    script.push_str(&format!(
        "{battle})\n  copy_var(\"result\", \"rom_7f0123\")\n  set_flag(\"continued\", true)\n}}\n"
    ));
    db.scripts.insert(
        map.script.clone().unwrap(),
        ScriptProgram::parse(&script).unwrap(),
    );
    WorldSim::new(db).unwrap()
}

fn roster(sim: &WorldSim) -> Vec<&str> {
    sim.active_battle()
        .unwrap()
        .enemies
        .iter()
        .map(|enemy| enemy.def_id.as_str())
        .collect()
}

#[test]
fn field_battle_filters_before_counting_and_keeps_repeated_enemies_in_slot_order() {
    let sim = field_battle(&[
        (-1, 1, true, NODE, 0),
        (0, 1, true, NODE, 0),
        (15, 1, true, NODE, 0),
        (1, 0, true, NODE, 0),
        (1, 14, true, NODE, 0),
        (3, 4, false, NODE, 0),
        (14, 13, true, BEETLE, 7),
        (1, 1, true, BEETLE, 1),
        (5, 6, true, NODE, 3),
    ]);
    assert_eq!(roster(&sim), [BEETLE, NODE, BEETLE]);
    assert!(!sim.flag("continued"));
}

#[test]
fn field_battle_consumes_six_candidates_before_resolving_slot_collisions() {
    let sim = field_battle(&[
        (1, 3, true, NODE, 1),
        (2, 3, true, NODE, 2),
        (3, 3, true, NODE, 3),
        (4, 3, true, NODE, 4),
        (5, 3, true, NODE, 5),
        (6, 3, true, BEETLE, 1),
        (7, 3, true, BEETLE, 0),
    ]);
    assert_eq!(roster(&sim), [BEETLE, NODE, NODE, NODE, NODE]);
}

#[test]
fn an_empty_field_battle_continues_the_handler() {
    let sim = field_battle(&[(1, 3, false, NODE, 1), (15, 3, true, NODE, 2)]);
    assert!(sim.active_battle().is_none());
    assert!(sim.flag("continued"));
}

#[test]
fn field_victory_replaces_the_requested_byte_before_the_handler_resumes() {
    for report in [true, false] {
        let mut sim = field_battle_result(
            &[
                (2, 3, true, BEETLE, 6),
                (3, 3, true, NODE, 3),
                (4, 3, true, BEETLE, 3),
                (5, 3, false, NODE, 4),
            ],
            report,
        );
        assert_eq!(roster(&sim), [BEETLE, BEETLE]);
        for tick in 0..10_000 {
            if sim.active_battle().is_none() {
                break;
            }
            assert_eq!(sim.var("rom_7f0123"), 129);
            sim.tick(InputFrame {
                confirm_pressed: tick % 8 == 0,
                ..Default::default()
            });
        }
        assert!(sim.flag("continued"));
        let expected = if report { (1 << 3) | (1 << 6) } else { 129 };
        assert_eq!(sim.var("result"), expected);
        assert_eq!(sim.portable_save_data().vars["rom_7f0123"], expected);
        for bit in 0..8 {
            assert_eq!(
                sim.flag(&format!("rom_7f0123_b{bit}")),
                expected & (1 << bit) != 0
            );
        }
    }
}

#[test]
fn empty_field_selection_leaves_the_result_alone() {
    let sim = field_battle_result(&[(1, 3, false, NODE, 1)], true);
    assert!(sim.flag("continued"));
    assert_eq!(sim.var("result"), 129);
}
