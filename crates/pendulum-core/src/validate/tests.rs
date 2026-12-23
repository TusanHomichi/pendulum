use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use pendulum_schema::{MapDef, MapExit, PaletteDef, Rgba8, SpriteAnimDef, SpriteClip, SpriteFrame};
use serde_json::{Value, json};

use crate::sim::SUBPIXELS_PER_PIXEL;
use crate::vfs::decode_counts;
use crate::{ContentError, PackSet, WorldSim, validate_and_mount, validate_packs, validate_plan};

#[path = "../../tests/support/map_pack.rs"]
mod map_pack;
use map_pack::{TempDir, synth_map, write_file, write_overlay, write_synth_base_pack};

fn write_synth_pack(dir: &Path, map_count: usize) -> Vec<MapDef> {
    let mut maps = write_synth_base_pack(dir, map_count);
    write_file(
        &dir.join("data/dialogue/intro.json"),
        &json!({
            "dlg.hello": {
                "speaker": "Guide",
                "lines": ["Hello from base"]
            }
        })
        .to_string(),
    );
    let palette = PaletteDef {
        id: "pal_base".to_owned(),
        colors: vec![
            Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            Rgba8 {
                r: 255,
                g: 255,
                b: 255,
                a: 255,
            },
        ],
        cycles: Vec::new(),
        keyframes: Vec::new(),
        reset_on_map_enter: false,
    };
    write_file(
        &dir.join("palettes/pal_base.json"),
        &serde_json::to_string_pretty(&palette).expect("palette"),
    );
    let anim = SpriteAnimDef {
        id: "anim_idle".to_owned(),
        sheet: "sprites/lead.png".to_owned(),
        palette: None,
        hitbox: None,
        clips: BTreeMap::from([(
            "idle".to_owned(),
            SpriteClip {
                looping: true,
                frames: vec![SpriteFrame {
                    x: 0,
                    y: 0,
                    width: 16,
                    height: 16,
                    offset_x: 0,
                    offset_y: 0,
                    flip_x: false,
                    flip_y: false,
                    duration_ticks: 10,
                }],
            },
        )]),
    };
    write_file(
        &dir.join("sprites/anim_idle.json"),
        &serde_json::to_string_pretty(&anim).expect("anim"),
    );
    write_file(
        &dir.join("scripts/intro.script"),
        "handler init(\"room_00\") {\n  set_flag(\"flag.init\", true)\n}\n",
    );

    for map in &mut maps {
        map.palette = Some("pal_base".to_owned());
        map.script = Some("intro".to_owned());
        write_file(
            &dir.join(format!("maps/{}.json", map.id)),
            &serde_json::to_string_pretty(&map).expect("map"),
        );
    }
    maps
}

fn map_decode_counts() -> Vec<(String, usize)> {
    decode_counts::snapshot()
        .into_iter()
        .filter(|(doc, _)| doc.starts_with("maps/"))
        .collect()
}

#[test]
fn validate_and_mount_and_plan_decode_each_map_once_without_retaining_in_stack() {
    let base = TempDir::new("decode-count-base");
    let expected_maps = write_synth_pack(base.path(), 4);
    let added_map = synth_map("room_added", "Added Room", 4, 4, 99);
    let added_json = serde_json::to_string_pretty(&added_map).expect("added");
    let overlay = TempDir::new("decode-count-overlay");
    write_overlay(
        overlay.path(),
        "map_overlay",
        json!({}),
        &[
            ("patches/maps/room_01.json", r#"{"name": "Patched Room 1"}"#),
            ("patches/maps/room_added.json", &added_json),
        ],
    );

    // 1. `validate_and_mount` + `into_parts()` decodes each MapDef and table exactly once.
    decode_counts::reset();
    let (report, mounted) = validate_and_mount([base.path(), overlay.path()]);
    assert!(report.is_ok(), "{}", report.format_human());
    let (stack, db) = mounted.expect("mounted").into_parts().expect("db");
    let counts = decode_counts::snapshot();
    for doc in [
        "maps/room_00.json",
        "maps/room_01.json",
        "maps/room_02.json",
        "maps/room_03.json",
        "maps/room_added.json",
        "palettes/pal_base.json",
        "sprites/anim_idle.json",
        "characters",
        "dialogue",
    ] {
        assert_eq!(
            counts.get(doc).copied(),
            Some(1),
            "expected single decode for {doc}, counts={counts:?}"
        );
    }
    assert_eq!(db.maps.len(), 5);
    assert_eq!(db.maps["room_00"], expected_maps[0]);
    assert_eq!(db.maps["room_01"].name, "Patched Room 1");
    assert_eq!(db.maps["room_added"], added_map);
    assert!(db.scripts.contains_key("intro"));

    // 2. `ContentStack` retains no decoded maps or cache: calling `load_database`
    // directly decodes from compact snapshots once per call while keeping
    // `SourceMap::parse_counts` at 1.
    decode_counts::reset();
    let reloaded = stack.load_database().expect("direct load_database");
    assert_eq!(reloaded.maps, db.maps);
    assert_eq!(
        map_decode_counts(),
        vec![
            ("maps/room_00.json".to_owned(), 1),
            ("maps/room_01.json".to_owned(), 1),
            ("maps/room_02.json".to_owned(), 1),
            ("maps/room_03.json".to_owned(), 1),
            ("maps/room_added.json".to_owned(), 1),
        ]
    );
    let second = stack.load_database().expect("second load_database");
    assert_eq!(second.maps, db.maps);
    for (doc, count) in map_decode_counts() {
        assert_eq!(count, 2, "expected uncached second decode for {doc}");
    }
    for ((label, path), &parse_count) in stack.sources().parse_counts() {
        assert_eq!(parse_count, 1, "expected single parse for {label}/{path}");
    }

    // 3. `validate_plan` + `into_parts()` and `validate_packs` also decode once.
    decode_counts::reset();
    let set = PackSet::open_dirs([base.path(), overlay.path()]).expect("open");
    let plan = set.plan_in_order();
    let (plan_report, plan_mount) = validate_plan(set, &plan);
    assert!(plan_report.is_ok(), "{}", plan_report.format_human());
    let (_plan_stack, plan_db) = plan_mount.expect("plan mount").into_parts().expect("db");
    assert_eq!(plan_db.maps, db.maps);
    for (doc, count) in map_decode_counts() {
        assert_eq!(count, 1, "validate_plan decoded {doc} {count} times");
    }

    decode_counts::reset();
    let report_only = validate_packs([base.path(), overlay.path()]);
    assert!(report_only.is_ok(), "{}", report_only.format_human());
    for (doc, count) in map_decode_counts() {
        assert_eq!(count, 1, "validate_packs decoded {doc} {count} times");
    }
}

#[test]
fn validate_and_mount_errors_preserve_eager_ledger_diagnostics_and_single_decode() {
    // 1. Eager kit syntax error fails before any MapDef decode.
    {
        let base = TempDir::new("err-syntax");
        write_synth_pack(base.path(), 2);
        write_file(&base.path().join("maps/room_01.json"), "{broken");
        decode_counts::reset();
        let (report, mounted) = validate_and_mount([base.path()]);
        assert!(!report.is_ok());
        assert!(mounted.is_none());
        assert!(report.diagnostics.iter().any(|d| d.code == "vfs.json"));
        assert!(
            map_decode_counts().is_empty(),
            "eager syntax failure must perform zero MapDef decodes"
        );
    }

    // 2. Opaque TileCell decode failure emits vfs.schema and ContentError::Decode once.
    {
        let base = TempDir::new("err-opaque");
        write_synth_pack(base.path(), 2);
        let map_path = base.path().join("maps/room_00.json");
        let mut raw: Value =
            serde_json::from_str(&fs::read_to_string(&map_path).expect("read")).expect("json");
        raw["layers"][0]["tiles"][0]["tile"] = json!("bad_u16");
        write_file(&map_path, &serde_json::to_string_pretty(&raw).expect("str"));

        decode_counts::reset();
        let (report, mounted) = validate_and_mount([base.path()]);
        assert!(report.diagnostics.iter().any(|d| d.code == "vfs.schema"));
        let mounted = mounted.expect("kit mounted opaque field");
        match mounted.into_parts() {
            Err(ContentError::Decode { doc, .. }) => assert_eq!(doc, "maps/room_00.json"),
            other => panic!("expected ContentError::Decode, got {other:?}"),
        }
        assert_eq!(
            decode_counts::snapshot().get("maps/room_00.json").copied(),
            Some(1)
        );
    }

    // 3. Duplicate map id and broken exit preserve ledger-derived file/line/col
    // under an unrelated overlay, fail `into_parts()`, and decode each map once.
    {
        let base = TempDir::new("err-cross");
        write_synth_pack(base.path(), 2);
        let mut bad_exit = synth_map("room_00", "Room 0", 4, 4, 1);
        bad_exit.exits.push(MapExit {
            id: "to_void".to_owned(),
            tile_x: 3,
            tile_y: 1,
            width: 1,
            height: 1,
            target_map: "missing_room".to_owned(),
            target_spawn: "start".to_owned(),
        });
        let base_room0 = base.path().join("maps/room_00.json");
        write_file(
            &base_room0,
            &serde_json::to_string_pretty(&bad_exit).expect("json"),
        );

        let overlay = TempDir::new("err-cross-overlay");
        write_overlay(
            overlay.path(),
            "unrelated_music",
            json!({}),
            &[("patches/maps/room_00.json", r#"{"music": "missing_room"}"#)],
        );

        decode_counts::reset();
        let (report, mounted) = validate_and_mount([base.path(), overlay.path()]);
        let diag = report
            .diagnostics
            .iter()
            .find(|d| d.code == "vfs.missing_map")
            .expect("missing_map diag");
        assert_eq!(diag.file.as_deref(), Some(base_room0.as_path()));
        assert!(diag.line.is_some() && diag.column.is_some());
        assert!(
            diag.source_line
                .as_deref()
                .is_some_and(|line| line.contains("missing_room"))
        );
        match mounted.expect("mounted").into_parts() {
            Err(ContentError::MissingExitMap { target, .. }) => assert_eq!(target, "missing_room"),
            other => panic!("expected MissingExitMap, got {other:?}"),
        }
        for (doc, count) in map_decode_counts() {
            assert_eq!(count, 1, "expected single decode for {doc}");
        }
    }

    // 4. Duplicate map id surfaces both vfs.duplicate_id and ContentError::DuplicateId once.
    {
        let base = TempDir::new("err-dup");
        write_synth_pack(base.path(), 2);
        let dup_path = base.path().join("maps/room_dup.json");
        write_file(
            &dup_path,
            &serde_json::to_string_pretty(&synth_map("room_01", "Dup", 4, 4, 2)).expect("dup"),
        );

        decode_counts::reset();
        let (report, mounted) = validate_and_mount([base.path()]);
        let dup_diag = report
            .diagnostics
            .iter()
            .find(|d| d.code == "vfs.duplicate_id")
            .expect("duplicate_id diag");
        assert_eq!(dup_diag.file.as_deref(), Some(dup_path.as_path()));
        assert!(dup_diag.line.is_some());
        match mounted.expect("mounted").into_parts() {
            Err(ContentError::DuplicateId { doc, id }) => {
                assert_eq!(doc, "maps");
                assert_eq!(id, "room_01");
            }
            other => panic!("expected DuplicateId, got {other:?}"),
        }
        for (doc, count) in map_decode_counts() {
            assert_eq!(count, 1, "expected single decode for {doc}");
        }
    }

    // 5. Script syntax error surfaces both `script.syntax` and `ContentError::Script` once.
    {
        let base = TempDir::new("err-script");
        write_synth_pack(base.path(), 2);
        write_file(
            &base.path().join("scripts/intro.script"),
            "not_a_handler {\n",
        );

        decode_counts::reset();
        let (report, mounted) = validate_and_mount([base.path()]);
        assert!(report.diagnostics.iter().any(|d| d.code == "script.syntax"));
        match mounted.expect("mounted").into_parts() {
            Err(ContentError::Script { .. }) => {}
            other => panic!("expected ContentError::Script, got {other:?}"),
        }
        for (doc, count) in map_decode_counts() {
            assert_eq!(count, 1, "expected single decode for {doc}");
        }
    }

    // 6. Non-boot-blocking validation error (`vfs.missing_palette`) reports the
    // error while `into_parts()` still succeeds (preserving playthrough semantics).
    {
        let base = TempDir::new("err-missing-palette");
        write_synth_pack(base.path(), 1);
        let mut map = synth_map("room_00", "Room 0", 4, 4, 1);
        map.palette = Some("missing_pal".to_owned());
        let map_path = base.path().join("maps/room_00.json");
        write_file(&map_path, &serde_json::to_string_pretty(&map).expect("map"));

        decode_counts::reset();
        let (report, mounted) = validate_and_mount([base.path()]);
        let diag = report
            .diagnostics
            .iter()
            .find(|d| d.code == "vfs.missing_palette")
            .expect("missing_palette diag");
        assert_eq!(diag.file.as_deref(), Some(map_path.as_path()));
        assert!(diag.line.is_some());
        let (_stack, db) = mounted
            .expect("mounted")
            .into_parts()
            .expect("missing palette is non-fatal for boot");
        assert_eq!(db.maps["room_00"].palette.as_deref(), Some("missing_pal"));
        for (doc, count) in map_decode_counts() {
            assert_eq!(count, 1, "expected single decode for {doc}");
        }
    }
}

#[test]
fn changing_source_after_validate_and_mount_keeps_validated_maps_and_scripts() {
    let base = TempDir::new("changing-source");
    let expected_maps = write_synth_pack(base.path(), 3);

    decode_counts::reset();
    let (report, mounted) = validate_and_mount([base.path()]);
    assert!(report.is_ok(), "{}", report.format_human());
    let mounted = mounted.expect("mounted");

    // Mutate and delete maps and scripts on disk before unpacking the database.
    write_file(&base.path().join("maps/room_00.json"), "{corrupted");
    fs::remove_file(base.path().join("maps/room_01.json")).expect("remove room_01");
    write_file(
        &base.path().join("scripts/intro.script"),
        "corrupted syntax {{{",
    );

    let (stack, db) = mounted.into_parts().expect("validated database");
    assert_eq!(db.maps.len(), 3);
    assert_eq!(db.maps["room_00"], expected_maps[0]);
    assert_eq!(db.maps["room_01"], expected_maps[1]);
    assert!(db.scripts.contains_key("intro"));
    for (doc, count) in map_decode_counts() {
        assert_eq!(count, 1, "changing source must not re-decode {doc}");
    }
    for ((label, path), &parse_count) in stack.sources().parse_counts() {
        assert_eq!(parse_count, 1, "expected single parse for {label}/{path}");
    }
}

#[test]
fn hot_reload_snapshot_reloads_with_single_map_decode_and_rejects_broken_edit() {
    let base = TempDir::new("hot-reload");
    let orig_maps = write_synth_pack(base.path(), 3);

    decode_counts::reset();
    let (report, mounted) = validate_and_mount([base.path()]);
    assert!(report.is_ok(), "{}", report.format_human());
    let (_stack, db) = mounted.expect("initial mount").into_parts().expect("db");
    for (doc, count) in map_decode_counts() {
        assert_eq!(count, 1, "initial boot decoded {doc} {count} times");
    }

    let mut sim = WorldSim::new(db).expect("sim");
    let mut save = sim.to_save_data();
    save.gold = 901;
    save.flags.insert("flag.persisted".to_owned(), true);
    save.player_x_subpx = (2 * 16 + 8) * SUBPIXELS_PER_PIXEL;
    save.player_y_subpx = (3 * 16 + 8) * SUBPIXELS_PER_PIXEL;
    sim.restore_save(&save).expect("restore save");

    // 1. Valid edit on disk reloads via `validate_and_mount`, decodes each map
    // once, updates map/script data, and preserves hot-reload snapshot state.
    let mut edited = orig_maps[0].clone();
    edited.name = "Reloaded Room 0".to_owned();
    edited.layers[0].tiles[0].tile = 777;
    write_file(
        &base.path().join("maps/room_00.json"),
        &serde_json::to_string_pretty(&edited).expect("edited"),
    );
    write_file(
        &base.path().join("scripts/intro.script"),
        "handler init(\"room_00\") {\n  set_flag(\"flag.reloaded_script\", true)\n}\n",
    );

    decode_counts::reset();
    let (reload_report, reloaded_mount) = validate_and_mount([base.path()]);
    assert!(reload_report.is_ok(), "{}", reload_report.format_human());
    let (reloaded_stack, reloaded_db) = reloaded_mount
        .expect("reloaded mount")
        .into_parts()
        .expect("reloaded db");
    for (doc, count) in map_decode_counts() {
        assert_eq!(count, 1, "reload decoded {doc} {count} times");
    }

    let new_sim = WorldSim::new(reloaded_db).expect("reloaded sim");
    let (sim, outcome) = new_sim
        .restore_hot_reload_snapshot(sim.hot_reload_snapshot())
        .expect("restore hot-reload snapshot");
    assert!(outcome.state_preserved);
    assert_eq!(sim.gold(), 901);
    assert!(sim.flag("flag.persisted"));
    assert_eq!(sim.current_map().name, "Reloaded Room 0");
    assert_eq!(sim.current_map().layers[0].tiles[0].tile, 777);

    // 2. Broken edit on disk fails eagerly with 0 MapDef decodes and leaves
    // the active simulation and mounted stack untouched.
    write_file(&base.path().join("maps/room_00.json"), "{broken");
    decode_counts::reset();
    let (bad_report, bad_mount) = validate_and_mount([base.path()]);
    assert!(!bad_report.is_ok());
    assert!(bad_mount.is_none());
    assert!(map_decode_counts().is_empty());
    assert_eq!(sim.current_map().name, "Reloaded Room 0");
    assert_eq!(
        reloaded_stack
            .load_database()
            .expect("prior stack intact")
            .maps["room_00"]
            .name,
        "Reloaded Room 0"
    );
}

#[test]
fn set_actor_sprite_validates_sprite_id_and_allows_builtin_trigger() {
    let base = TempDir::new("sprite_check");
    write_synth_pack(base.path(), 1);
    write_file(
        &base.path().join("sprites/png_only.png"),
        "not-a-sprite-anim-def",
    );
    write_file(
        &base.path().join("scripts/intro.script"),
        r#"handler init("room_00") {
  set_actor_sprite("guide", "trigger")
  set_actor_sprite("guide", "anim_idle")
  set_actor_sprite("guide", "anim_idlx")
  set_actor_sprite("guide", "png_only")
}
"#,
    );

    let report = validate_packs([base.path()]);
    let sprite_diags: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.code == "script.missing_sprite")
        .collect();
    assert_eq!(
        sprite_diags.len(),
        2,
        "expected missing_sprite diagnostics for both anim_idlx and png_only (no SpriteAnimDef), got:\n{}",
        report.format_human()
    );
    assert!(sprite_diags.iter().any(|d| d.message.contains("anim_idlx")
        && d.suggestion.as_deref() == Some("did you mean `anim_idle`?")));
    assert!(sprite_diags.iter().any(|d| d.message.contains("png_only")));
}
