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
