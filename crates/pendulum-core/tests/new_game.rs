use std::path::Path;

use pendulum_core::{ContentStack, GameDatabase, InputFrame, ScriptProgram, WorldSim};
use pendulum_schema::{MapExit, MapSpawn};

fn sandbox() -> GameDatabase {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
    ContentStack::mount([path])
        .unwrap()
        .load_database()
        .unwrap()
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
