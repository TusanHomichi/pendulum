use std::path::Path;

use pendulum_core::{ContentStack, InputFrame, ScriptProgram, WorldSim};

#[test]
fn new_game_runs_before_init_and_never_repeats_on_return_or_restore() {
    let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
    let mut db = ContentStack::mount([sandbox])
        .unwrap()
        .load_database()
        .unwrap();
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
  set_var("visits", 4)
}}
"#
    ))
    .unwrap();
    db.scripts.insert(script, program);
    let mut sim = WorldSim::new(db).unwrap();
    assert_eq!(sim.gold(), 17);
    assert_eq!(sim.to_save_data().vars["visits"], 5);
    sim.enter_map(&map, None).unwrap();
    let save = sim.to_save_data();
    assert_eq!(save.gold, 17);
    assert_eq!(save.vars["visits"], 6);
    sim.restore_save(&save).unwrap();
    assert_eq!(sim.gold(), 17);
    assert_eq!(sim.to_save_data().vars["visits"], 6);
}

#[test]
fn enter_row_needs_a_player_crossing_and_preserves_a_one_time_guard() {
    let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
    let mut db = ContentStack::mount([sandbox])
        .unwrap()
        .load_database()
        .unwrap();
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
