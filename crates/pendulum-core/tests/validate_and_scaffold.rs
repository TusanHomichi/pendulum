use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pendulum_core::{
    ContentError, ContentStack, DiagnosticSeverity, InputFrame, ScaffoldError, ScaffoldOptions,
    ScriptProgram, WorldSim, map_def_to_tiled, scaffold_pack, tiled_to_map_def, validate_packs,
    vscode_settings_json,
};
use pendulum_schema::{
    ActorSpawn, Element, ElementAffinity, EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule,
    EnemyStatChange, EnemyStatOp, MapDef, MapExit,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "pendulum-validate-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn step_towards(sim: &mut WorldSim, target_x: u16, target_y: u16) {
    let mut step = InputFrame::default();
    let dest_x = f32::from(target_x) * 16.0 + 8.0;
    let dest_y = f32::from(target_y) * 16.0 + 8.0;
    for _ in 0..240 {
        let (px, py) = sim.player_pos_px();
        if (px - dest_x).abs() <= 1.5 && (py - dest_y).abs() <= 1.5 {
            break;
        }
        step.move_x = if px < dest_x - 1.5 {
            1
        } else if px > dest_x + 1.5 {
            -1
        } else {
            0
        };
        step.move_y = if py < dest_y - 1.5 {
            1
        } else if py > dest_y + 1.5 {
            -1
        } else {
            0
        };
        step.confirm_pressed = false;
        sim.tick(step);
    }
}

#[test]
fn sandbox_pack_validates_cleanly_with_zero_errors_and_warnings() {
    let sandbox = repo_root().join("packs/sandbox");
    let report = validate_packs([&sandbox]);
    assert_eq!(
        report.diagnostics,
        Vec::new(),
        "sandbox pack should have 0 diagnostics:\n{}",
        report.format_human()
    );
    assert!(report.is_ok());
    assert_eq!(report.pack_ids, vec!["sandbox"]);
}

#[test]
fn template_pack_validates_cleanly_plays_through_and_roundtrips_tiled() {
    let root = repo_root();
    let sandbox = root.join("packs/sandbox");
    let template = root.join("packs/template");

    let report = validate_packs([&template]);
    assert_eq!(
        report.diagnostics,
        Vec::new(),
        "template pack should validate with 0 errors/warnings:\n{}",
        report.format_human()
    );

    let expected_vscode = vscode_settings_json("../../schemas");
    let actual_vscode = fs::read_to_string(template.join(".vscode/settings.json"))
        .expect("read template .vscode/settings.json");
    assert_eq!(actual_vscode, expected_vscode);

    let stack = ContentStack::mount([&sandbox, &template]).expect("mount template over sandbox");
    assert_eq!(stack.packs().len(), 1);
    assert_eq!(stack.packs()[0].manifest.id.as_str(), "template");

    let db = stack.load_database().expect("load template database");
    let map: MapDef = serde_json::from_str(
        &fs::read_to_string(template.join("maps/starlight_clearing.json")).unwrap(),
    )
    .unwrap();
    let tiled = map_def_to_tiled(&map).expect("export template map to Tiled");
    let roundtripped = tiled_to_map_def(&tiled).expect("reimport template map");
    assert_eq!(roundtripped, map);

    let mut sim = WorldSim::new(db).expect("boot template world sim");
    assert_eq!(sim.current_map().id, "starlight_clearing");

    // Walk adjacent to Clearing Guide (tile 7, 6) from (3, 7), face right, and activate.
    step_towards(&mut sim, 6, 6);
    sim.tick(InputFrame {
        move_x: 1,
        ..Default::default()
    });
    sim.tick(InputFrame {
        confirm_pressed: true,
        ..Default::default()
    });
    for _ in 0..8 {
        if sim.active_dialogue().is_none() {
            break;
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..Default::default()
        });
    }
    assert!(sim.flag("met_guide"));
    assert_eq!(sim.item_count("item.lantern_sigil"), 1);

    // Walk south around Clearing Guide (solid at 7, 6), then east/north to (11, 6) facing Starlight Waystone (11, 5).
    step_towards(&mut sim, 7, 8);
    step_towards(&mut sim, 11, 6);
    sim.tick(InputFrame {
        move_y: -1,
        ..Default::default()
    });
    sim.tick(InputFrame {
        confirm_pressed: true,
        ..Default::default()
    });
    assert!(
        sim.active_choice().is_some(),
        "expected waystone choice prompt"
    );
    sim.tick(InputFrame {
        confirm_pressed: true,
        ..Default::default()
    });
    for _ in 0..24 {
        sim.tick(InputFrame::default());
    }
    for _ in 0..6 {
        if sim.active_ending().is_some() {
            break;
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..Default::default()
        });
    }

    assert!(sim.flag("lit_beacon"));
    let ending = sim.active_ending().expect("expected ending.first_dawn");
    assert_eq!(ending.ending_id, "ending.first_dawn");
}

#[test]
fn collects_multiple_errors_with_file_line_column_and_typo_suggestions() {
    let dir = temp_dir("multi-errors");
    scaffold_pack(
        &dir,
        &ScaffoldOptions {
            id: "broken_pack".to_string(),
            name: "Broken Pack".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold baseline pack");

    // Break an enemy/shop/character reference across JSON files simultaneously.
    fs::write(
        dir.join("data/shops.json"),
        r#"{
  "shop.broken": {
    "name": "Broken Shop",
    "items": ["item.meadow_tonc"]
  }
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("data/enemies.json"),
        r#"{
  "enemy.slime": {
    "name": "Meadow Slime",
    "sprite": "sprites/slime",
    "stats": {
      "hp": 30, "mp": 0, "power": 6, "speed": 6,
      "magic": 3, "defense": 4, "magic_defense": 3
    },
    "exp": 5, "gold": 10, "tech_points": 1
  }
}
"#,
    )
    .unwrap();

    // Introduce multiple script errors AND cross-reference errors + warnings in one script.
    fs::write(
        dir.join("scripts/opening_clearing.script"),
        concat!(
            "handler init(\"opening_clearing\") {\n",
            "  sayy(\"guide.greeting\")\n",
            "  if flag(\"met_guied\") {\n",
            "    set_actor_visible(\"guid\", false)\n",
            "  }\n",
            "}\n",
            "\n",
            "handler activate(\"guide\") {\n",
            "  say(\"guide.greting\")\n",
            "  give_item(\"item.beacon_crst\", 1)\n",
            "  warp(\"opening_clearing\", \"strt\")\n",
            "  start_battle(\"ambush\", \"enemy.slim\")\n",
            "  open_shop(\"shop.brokn\")\n",
            "  trigger_ending(\"ending.first_horizn\")\n",
            "}\n",
        ),
    )
    .unwrap();

    let report = validate_packs([&dir]);
    assert!(!report.is_ok());
    assert!(
        report.error_count() >= 8,
        "expected >= 8 errors across shop + script syntax + script refs, got:\n{}",
        report.format_human()
    );
    assert!(
        report.warning_count() >= 2,
        "expected unknown flag & actor warnings, got:\n{}",
        report.format_human()
    );

    let formatted = report.format_human();
    assert!(formatted.contains("did you mean `say`?"), "{formatted}");
    assert!(
        formatted.contains("did you mean `item.meadow_tonic`?"),
        "{formatted}"
    );
    assert!(
        formatted.contains("did you mean `met_guide`?"),
        "{formatted}"
    );
    assert!(formatted.contains("did you mean `guide`?"), "{formatted}");
    assert!(
        formatted.contains("did you mean `guide.greeting`?"),
        "{formatted}"
    );
    assert!(
        formatted.contains("did you mean `item.beacon_crest`?"),
        "{formatted}"
    );
    assert!(formatted.contains("did you mean `start`?"), "{formatted}");
    assert!(
        formatted.contains("did you mean `enemy.slime`?"),
        "{formatted}"
    );
    assert!(
        formatted.contains("did you mean `shop.broken`?"),
        "{formatted}"
    );
    assert!(
        formatted.contains("did you mean `ending.first_horizon`?"),
        "{formatted}"
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Warning && d.code == "script.unknown_flag"),
        "{formatted}"
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Warning && d.code == "script.unknown_actor"),
        "{formatted}"
    );
    assert!(
        report
            .diagnostics
            .iter()
            .filter(|d| d.file.is_some())
            .all(|d| d.line.is_some() && d.column.is_some()),
        "every file-backed diagnostic should include line and column: {:#?}",
        report.diagnostics
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn scaffold_pack_generates_valid_tc_and_addon_packs_and_refuses_invalid_targets() {
    let sandbox = repo_root().join("packs/sandbox");
    let tc_dir = temp_dir("scaffold-tc");
    let addon_dir = temp_dir("scaffold-addon");

    let tc_out = scaffold_pack(
        &tc_dir,
        &ScaffoldOptions {
            id: "star_tale".to_string(),
            name: "Star Tale".to_string(),
            author: "Test Author".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold TC pack");
    assert!(
        tc_out
            .files
            .iter()
            .any(|p| p.ends_with(".vscode/settings.json"))
    );
    assert!(tc_out.dependencies.is_empty());

    let tc_report = validate_packs([&tc_dir]);
    assert_eq!(
        tc_report.diagnostics,
        Vec::new(),
        "scaffolded TC pack must validate with 0 diagnostics:\n{}",
        tc_report.format_human()
    );
    let tc_stack = ContentStack::mount([&tc_dir]).expect("mount scaffolded TC pack");
    let tc_db = tc_stack
        .load_database()
        .expect("load scaffolded TC database");
    let tc_sim = WorldSim::new(tc_db).expect("boot scaffolded TC sim");
    assert_eq!(tc_sim.current_map().id, "opening_clearing");

    // Refuses non-empty target directory cleanly
    let err = scaffold_pack(
        &tc_dir,
        &ScaffoldOptions {
            id: "duplicate".to_string(),
            name: "Dup".to_string(),
            author: "A".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect_err("must refuse non-empty directory");
    assert!(matches!(err, ScaffoldError::TargetNotEmpty(_)), "{err:?}");

    // Refuses unsafe or uppercase pack IDs and conflicting dependency + total_conversion
    for bad_id in ["../escape", "BadId", "-leading-dash", ""] {
        let bad_id_err = scaffold_pack(
            &addon_dir,
            &ScaffoldOptions {
                id: bad_id.to_string(),
                name: "Bad".to_string(),
                author: "A".to_string(),
                total_conversion: false,
                dependency: Some("sandbox".to_string()),
                schemas_rel_path: None,
            },
        )
        .expect_err("must reject invalid pack id");
        assert!(
            matches!(bad_id_err, ScaffoldError::InvalidPackId(..)),
            "{bad_id_err:?}"
        );
    }

    let conflict_err = scaffold_pack(
        &addon_dir,
        &ScaffoldOptions {
            id: "bad_combo".to_string(),
            name: "Bad Combo".to_string(),
            author: "A".to_string(),
            total_conversion: true,
            dependency: Some("sandbox".to_string()),
            schemas_rel_path: None,
        },
    )
    .expect_err("must reject dependency + total_conversion");
    assert!(
        matches!(conflict_err, ScaffoldError::DependencyOnTotalConversion),
        "{conflict_err:?}"
    );

    // Scaffolds valid addon layered atop sandbox
    let addon_out = scaffold_pack(
        &addon_dir,
        &ScaffoldOptions {
            id: "clockwork_plus".to_string(),
            name: "Clockwork Plus".to_string(),
            author: "Modder".to_string(),
            total_conversion: false,
            dependency: Some("sandbox".to_string()),
            schemas_rel_path: None,
        },
    )
    .expect("scaffold addon pack");
    assert_eq!(addon_out.dependencies, vec!["sandbox"]);

    let addon_report = validate_packs([&sandbox, &addon_dir]);
    assert_eq!(
        addon_report.diagnostics,
        Vec::new(),
        "scaffolded addon pack over sandbox must validate cleanly:\n{}",
        addon_report.format_human()
    );

    let _ = fs::remove_dir_all(&tc_dir);
    let _ = fs::remove_dir_all(&addon_dir);
}

#[test]
fn validate_packs_points_a_legacy_folder_at_its_pack_json() {
    let dir = temp_dir("legacy-manifest");
    fs::write(
        dir.join("pack.json"),
        r#"{"id": "old", "name": "Old", "version": "0.1.0", "author": "Test"}"#,
    )
    .unwrap();
    let report = validate_packs(std::slice::from_ref(&dir));
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(report.error_count(), 1, "{report:?}");
    let diag = &report.diagnostics[0];
    assert_eq!(diag.code, "vfs.manifest");
    assert_eq!(diag.file.as_deref(), Some(dir.join("pack.json").as_path()));
    assert!(diag.message.contains("pack.json"), "{}", diag.message);
}

#[test]
fn validate_packs_locates_broken_root_files_and_checks_overlay_patches() {
    let base_dir = temp_dir("override-base");
    let overlay_dir = temp_dir("override-top");

    scaffold_pack(
        &base_dir,
        &ScaffoldOptions {
            id: "base_tc".to_string(),
            name: "Base TC".to_string(),
            author: "A".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .unwrap();
    let map_path = base_dir.join("maps/opening_clearing.json");
    let clean_map = fs::read_to_string(&map_path).unwrap();

    // A broken root file is reported at its own line and column; an overlay
    // patches documents and cannot hide one.
    fs::write(&map_path, "{ invalid json").unwrap();
    let broken = validate_packs([&base_dir]);
    assert!(
        broken.diagnostics.iter().any(|d| d.code == "vfs.json"
            && d.file.as_deref() == Some(map_path.as_path())
            && d.line == Some(1)),
        "expected vfs.json in the broken map:\n{}",
        broken.format_human()
    );
    fs::write(&map_path, &clean_map).unwrap();

    fs::write(
        overlay_dir.join("mod.json"),
        r#"{
  "schema_version": 1,
  "id": "fix_overlay",
  "name": "Fix Overlay",
  "version": "0.1.0",
  "kind": "overlay",
  "authors": ["A"],
  "requires": {"base_tc": "*"}
}
"#,
    )
    .unwrap();
    fs::create_dir_all(overlay_dir.join("patches/maps")).unwrap();
    fs::write(
        overlay_dir.join("patches/maps/opening_clearing.json"),
        r#"{"name": "Patched Clearing"}"#,
    )
    .unwrap();
    let patched = validate_packs([&base_dir, &overlay_dir]);
    assert_eq!(
        patched.diagnostics,
        Vec::new(),
        "a sparse map patch should validate cleanly:\n{}",
        patched.format_human()
    );

    // A new map member declaring an existing internal `id` is a duplicate.
    fs::write(
        overlay_dir.join("patches/maps/duplicate_name.json"),
        &clean_map,
    )
    .unwrap();
    let dup_report = validate_packs([&base_dir, &overlay_dir]);
    assert!(
        dup_report
            .diagnostics
            .iter()
            .any(|d| d.code == "vfs.duplicate_id"),
        "expected vfs.duplicate_id:\n{}",
        dup_report.format_human()
    );

    // Typo hints reach into an overlay's record patch.
    let _ = fs::remove_file(overlay_dir.join("patches/maps/duplicate_name.json"));
    fs::create_dir_all(overlay_dir.join("patches/data")).unwrap();
    fs::write(
        overlay_dir.join("patches/data/endings.json"),
        r#"{
  "ending.first_horizon": {
    "required_flags": ["lit_shrin"]
  }
}
"#,
    )
    .unwrap();
    let typo_report = validate_packs([&base_dir, &overlay_dir]);
    assert!(
        typo_report
            .format_human()
            .contains("did you mean `lit_shrine`?"),
        "expected ending flag typo suggestion:\n{}",
        typo_report.format_human()
    );

    let _ = fs::remove_dir_all(&base_dir);
    let _ = fs::remove_dir_all(&overlay_dir);
}

#[test]
fn script_parse_with_diagnostics_reports_multiple_errors_and_suggestions() {
    let source = concat!(
        "handler activate(\"guide\") {\n",
        "  sayy(\"étoile\")\n",
        "  move_actor(\"héro\", bad_x, 2)\n",
        "}\n",
    );

    let (program, diags) =
        ScriptProgram::parse_with_diagnostics(source, Some(Path::new("demo.script")));
    assert!(program.is_none());
    assert_eq!(diags.len(), 2, "expected 2 errors, got: {diags:#?}");

    assert_eq!(diags[0].code, "script.unknown_command");
    assert_eq!(diags[0].line, Some(2));
    assert_eq!(diags[0].column, Some(3));
    assert_eq!(diags[0].suggestion.as_deref(), Some("did you mean `say`?"));
    assert!(diags[0].format_human().contains("demo.script:2:3"));

    assert_eq!(diags[1].line, Some(3));
    assert_eq!(diags[1].column, Some(22));
    assert_eq!(diags[1].span_len, 5);
    assert!(diags[1].format_human().contains("demo.script:3:22"));
}

#[test]
fn rejects_activate_and_touch_handlers_targeting_missing_bound_actors() {
    let dir = temp_dir("missing-handler-actor");
    scaffold_pack(
        &dir,
        &ScaffoldOptions {
            id: "handler_typo".to_string(),
            name: "Handler Typo".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold baseline pack");

    fs::write(
        dir.join("scripts/opening_clearing.script"),
        concat!(
            "handler activate(\"guidee\") {\n",
            "  say(\"guide.greeting\")\n",
            "}\n",
            "handler touch(\"shrin\") {\n",
            "  say(\"guide.again\")\n",
            "}\n",
        ),
    )
    .unwrap();

    let report = validate_packs([&dir]);
    assert!(!report.is_ok());

    let missing_actor_diags: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Error && d.code == "script.missing_actor")
        .collect();
    assert_eq!(
        missing_actor_diags.len(),
        2,
        "expected 2 script.missing_actor errors, got:\n{}",
        report.format_human()
    );
    assert_eq!(missing_actor_diags[0].line, Some(1));
    assert_eq!(missing_actor_diags[0].column, Some(18));
    assert_eq!(missing_actor_diags[1].line, Some(4));
    assert_eq!(missing_actor_diags[1].column, Some(15));

    let formatted = report.format_human();
    assert!(formatted.contains("did you mean `guide`?"), "{formatted}");
    assert!(formatted.contains("did you mean `shrine`?"), "{formatted}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_init_handler_targeting_unbound_map() {
    let dir = temp_dir("missing-handler-init");
    scaffold_pack(
        &dir,
        &ScaffoldOptions {
            id: "init_typo".to_string(),
            name: "Init Typo".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold baseline pack");

    fs::write(
        dir.join("scripts/opening_clearing.script"),
        "handler init(\"opening_clearng\") {\n  say(\"guide.greeting\")\n}\n",
    )
    .unwrap();

    let report = validate_packs([&dir]);
    assert!(!report.is_ok());
    let init_diag = report
        .diagnostics
        .iter()
        .find(|d| d.severity == DiagnosticSeverity::Error && d.code == "script.missing_map")
        .unwrap_or_else(|| {
            panic!(
                "expected script.missing_map error, got:\n{}",
                report.format_human()
            )
        });
    assert_eq!(init_diag.line, Some(1));
    assert_eq!(init_diag.column, Some(14));
    assert!(
        report
            .format_human()
            .contains("did you mean `opening_clearing`?"),
        "{}",
        report.format_human()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn scaffold_pack_resolves_schema_paths_for_external_and_nested_dirs() {
    let root = temp_dir("schema-resolve");
    let pack_dir = root.join("nested/deep_pack");
    scaffold_pack(
        &pack_dir,
        &ScaffoldOptions {
            id: "deep_story".to_string(),
            name: "Deep Story".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold nested external pack");

    let settings: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(pack_dir.join(".vscode/settings.json")).unwrap())
            .unwrap();
    let mappings = settings["json.schemas"].as_array().expect("schema list");
    assert!(!mappings.is_empty());
    for mapping in mappings {
        let url = mapping["url"].as_str().expect("schema url string");
        assert!(!url.starts_with("../../schemas/"), "{url}");
        assert!(
            pack_dir.join(url).is_file(),
            "expected resolved schema URL '{url}' from '{}' to exist on disk",
            pack_dir.display()
        );
    }

    let custom_dir = root.join("custom_override");
    scaffold_pack(
        &custom_dir,
        &ScaffoldOptions {
            id: "custom_schema".to_string(),
            name: "Custom Schema".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: Some("https://example.invalid/schemas".to_string()),
        },
    )
    .expect("scaffold pack with custom schemas path");
    let custom_settings: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(custom_dir.join(".vscode/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        custom_settings["json.schemas"][0]["url"].as_str(),
        Some("https://example.invalid/schemas/characters.schema.json")
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rejects_out_of_bounds_map_spawns_exits_and_actors() {
    let dir = temp_dir("map-bounds");
    scaffold_pack(
        &dir,
        &ScaffoldOptions {
            id: "oob_pack".to_string(),
            name: "Out of Bounds Pack".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold baseline pack");

    let map_path = dir.join("maps/opening_clearing.json");
    let mut map: MapDef =
        serde_json::from_str(&fs::read_to_string(&map_path).unwrap()).expect("parse map");
    map.spawns[0].tile_x = map.width;
    map.exits.push(MapExit {
        id: "bad_exit".to_string(),
        tile_x: map.width - 1,
        tile_y: 0,
        width: 2,
        height: 1,
        target_map: "opening_clearing".to_string(),
        target_spawn: "start".to_string(),
    });
    map.actors.push(ActorSpawn {
        id: "offscreen_npc".to_string(),
        name: "Offscreen".to_string(),
        sprite: "sprites/npc".to_string(),
        tile_x: 0,
        tile_y: map.height,
        solid: true,
        tint: [255, 255, 255, 255],
    });
    fs::write(&map_path, serde_json::to_string_pretty(&map).unwrap()).unwrap();

    let report = validate_packs([&dir]);
    assert!(!report.is_ok());
    for code in ["vfs.invalid_spawn", "vfs.invalid_exit", "vfs.invalid_actor"] {
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Error && d.code == code),
            "expected {code} error diagnostic, got:\n{}",
            report.format_human()
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn collects_multiple_invalid_rules_within_single_enemy_ai_and_configs() {
    let dir = temp_dir("multi-rule-errors");
    scaffold_pack(
        &dir,
        &ScaffoldOptions {
            id: "multi_rule_pack".to_string(),
            name: "Multi Rule Pack".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold baseline pack");

    let mut enemy_ai = BTreeMap::new();
    enemy_ai.insert(
        "ai.broken_boss".to_string(),
        EnemyAiDef {
            turn_rules: vec![
                EnemyAiRule {
                    condition: EnemyAiCondition::TurnModulo {
                        every: 0,
                        offset: 0,
                    },
                    action: EnemyAiAction::ReviveMultipartPart {
                        label: "Rebuild".to_string(),
                        hp_pct: 0,
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::HpBelowPct { pct: 150 },
                    action: EnemyAiAction::Heal {
                        label: "Mend".to_string(),
                        power: 10,
                        target: Default::default(),
                    },
                    cooldown_turns: 0,
                },
            ],
            counter_rules: vec![EnemyAiRule {
                condition: EnemyAiCondition::HpAtOrAbovePct { pct: 120 },
                action: EnemyAiAction::ReviveMultipartPart {
                    label: "Restore".to_string(),
                    hp_pct: 105,
                },
                cooldown_turns: 0,
            }],
        },
    );
    fs::write(
        dir.join("data/enemy_ai.json"),
        serde_json::to_string_pretty(&enemy_ai).unwrap(),
    )
    .unwrap();

    fs::write(
        dir.join("data/endings.json"),
        r#"{
  "ending.broken": {
    "title": "",
    "epilogue_lines": []
  }
}
"#,
    )
    .unwrap();

    let report = validate_packs([&dir]);
    assert!(!report.is_ok());

    let ai_errors: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Error && d.code == "vfs.invalid_enemy_ai")
        .collect();
    assert_eq!(
        ai_errors.len(),
        5,
        "expected 5 vfs.invalid_enemy_ai errors across turn and counter rules, got:\n{}",
        report.format_human()
    );

    let ending_errors: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Error && d.code == "vfs.invalid_ending")
        .collect();
    assert_eq!(
        ending_errors.len(),
        2,
        "expected 2 vfs.invalid_ending errors on ending.broken, got:\n{}",
        report.format_human()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_out_of_bounds_move_actor_and_move_player_destinations() {
    let dir = temp_dir("oob-script-move");
    scaffold_pack(
        &dir,
        &ScaffoldOptions {
            id: "oob_move".to_string(),
            name: "OOB Move".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold baseline pack");

    fs::write(
        dir.join("scripts/opening_clearing.script"),
        concat!(
            "handler activate(\"guide\") {\n",
            "  move_actor(\"guide\", 16, 4)\n",
            "  move_player(3, 12)\n",
            "}\n",
        ),
    )
    .unwrap();

    let report = validate_packs([&dir]);
    assert!(!report.is_ok());

    let oob_errors: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Error && d.code == "script.out_of_bounds")
        .collect();
    assert_eq!(
        oob_errors.len(),
        2,
        "expected 2 script.out_of_bounds errors, got:\n{}",
        report.format_human()
    );
    assert_eq!(oob_errors[0].line, Some(2));
    assert_eq!(oob_errors[0].column, Some(23));
    assert_eq!(oob_errors[1].line, Some(3));
    assert_eq!(oob_errors[1].column, Some(18));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn validates_composite_all_of_chance_pct_and_random_choice_enemy_ai_rules() {
    let dir = temp_dir("composite-enemy-ai");
    scaffold_pack(
        &dir,
        &ScaffoldOptions {
            id: "composite_ai_pack".to_string(),
            name: "Composite AI Pack".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold baseline pack");

    fs::write(
        dir.join("data/enemies.json"),
        r#"{
  "enemy.clockwork_beetle": {
    "name": "Clockwork Beetle",
    "sprite": "sprites/voyager",
    "stats": { "hp": 40, "mp": 0, "power": 10, "speed": 10, "magic": 5, "defense": 6, "magic_defense": 6 },
    "exp": 10,
    "gold": 12,
    "tech_points": 2
  }
}"#,
    )
    .unwrap();

    let valid_ai = BTreeMap::from([(
        "ai.valid_combo".to_string(),
        EnemyAiDef {
            turn_rules: vec![
                EnemyAiRule {
                    condition: EnemyAiCondition::AllOf {
                        conditions: vec![
                            EnemyAiCondition::HpBelow { hp: 250 },
                            EnemyAiCondition::HpBelowPct { pct: 50 },
                            EnemyAiCondition::ChancePct { pct: 50 },
                            EnemyAiCondition::EnemyPresent {
                                enemy_id: "enemy.clockwork_beetle".to_string(),
                            },
                            EnemyAiCondition::TimesHitAtLeast { count: 2 },
                        ],
                    },
                    action: EnemyAiAction::RandomChoice {
                        choices: vec![
                            EnemyAiAction::Attack {
                                label: "Strike".to_string(),
                                power_pct: 100,
                                element: pendulum_schema::Element::Physical,
                                target: Default::default(),
                                inflicts_status: Vec::new(),
                            },
                            EnemyAiAction::Wait {
                                label: "Wait".to_string(),
                            },
                        ],
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::OnMagicHit,
                    action: EnemyAiAction::Wait {
                        label: "Wait".to_string(),
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::OnTechHit {
                        tech_id: "tech.ember_arc".to_string(),
                    },
                    action: EnemyAiAction::ModifyStats {
                        label: "Stat Shift".to_string(),
                        changes: vec![
                            EnemyStatChange::Defense {
                                op: EnemyStatOp::Set,
                                value: 127,
                            },
                            EnemyStatChange::ElementAffinity {
                                element: Element::Fire,
                                affinity: ElementAffinity::Absorb,
                            },
                        ],
                        target: Default::default(),
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::AliveAlliesLessThan { count: 3 },
                    action: EnemyAiAction::ReviveAlly {
                        label: "Restore".to_string(),
                        hp_pct: 100,
                        fixed_hp: None,
                        revive_all: true,
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::Always,
                    action: EnemyAiAction::Cycle {
                        steps: vec![
                            EnemyAiAction::Wait {
                                label: "Wait".to_string(),
                            },
                            EnemyAiAction::ReviveAlly {
                                label: "Restore One HP".to_string(),
                                hp_pct: 1,
                                fixed_hp: Some(1),
                                revive_all: true,
                            },
                            EnemyAiAction::Flee {
                                label: "Flee".to_string(),
                            },
                        ],
                    },
                    cooldown_turns: 0,
                },
            ],
            counter_rules: vec![EnemyAiRule {
                condition: EnemyAiCondition::OnDefeated,
                action: EnemyAiAction::Sequence {
                    steps: vec![EnemyAiAction::Attack {
                        label: "Parting Shot".to_string(),
                        power_pct: 100,
                        element: pendulum_schema::Element::Physical,
                        target: Default::default(),
                        inflicts_status: Vec::new(),
                    }],
                    min_alive_allies: 2,
                },
                cooldown_turns: 0,
            }],
        },
    )]);
    fs::write(
        dir.join("data/enemy_ai.json"),
        serde_json::to_string_pretty(&valid_ai).unwrap(),
    )
    .unwrap();
    let ok_report = validate_packs([&dir]);
    assert!(ok_report.is_ok(), "{}", ok_report.format_human());

    let invalid_ai = BTreeMap::from([(
        "ai.broken_combo".to_string(),
        EnemyAiDef {
            turn_rules: vec![
                EnemyAiRule {
                    condition: EnemyAiCondition::ChancePct { pct: 101 },
                    action: EnemyAiAction::RandomChoice {
                        choices: Vec::new(),
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::AllOf {
                        conditions: Vec::new(),
                    },
                    action: EnemyAiAction::RandomChoice {
                        choices: vec![EnemyAiAction::ReviveMultipartPart {
                            label: "Nested".to_string(),
                            hp_pct: 0,
                        }],
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::EnemyPresent {
                        enemy_id: " ".to_string(),
                    },
                    action: EnemyAiAction::Wait {
                        label: "Wait".to_string(),
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::OnTechHit {
                        tech_id: String::new(),
                    },
                    action: EnemyAiAction::Wait {
                        label: "Wait".to_string(),
                    },
                    cooldown_turns: 0,
                },
            ],
            counter_rules: vec![
                EnemyAiRule {
                    condition: EnemyAiCondition::OnDefeated,
                    action: EnemyAiAction::Sequence {
                        steps: Vec::new(),
                        min_alive_allies: 0,
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::OnDamaged,
                    action: EnemyAiAction::ModifyStats {
                        label: "Empty Shift".to_string(),
                        changes: Vec::new(),
                        target: Default::default(),
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::Always,
                    action: EnemyAiAction::ReviveAlly {
                        label: "Invalid Revive".to_string(),
                        hp_pct: 101,
                        fixed_hp: Some(0),
                        revive_all: false,
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::Always,
                    action: EnemyAiAction::Cycle { steps: Vec::new() },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::HpBelow { hp: 0 },
                    action: EnemyAiAction::Wait {
                        label: "Wait".to_string(),
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::EnemyAbsent {
                        enemy_id: "enemy.typo".to_string(),
                    },
                    action: EnemyAiAction::Wait {
                        label: "Wait".to_string(),
                    },
                    cooldown_turns: 0,
                },
                EnemyAiRule {
                    condition: EnemyAiCondition::OnTechHit {
                        tech_id: "tech.typo".to_string(),
                    },
                    action: EnemyAiAction::Wait {
                        label: "Wait".to_string(),
                    },
                    cooldown_turns: 0,
                },
            ],
        },
    )]);
    fs::write(
        dir.join("data/enemy_ai.json"),
        serde_json::to_string_pretty(&invalid_ai).unwrap(),
    )
    .unwrap();
    let bad_report = validate_packs([&dir]);
    assert!(!bad_report.is_ok());
    let ai_errors: Vec<_> = bad_report
        .diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Error && d.code == "vfs.invalid_enemy_ai")
        .collect();
    assert_eq!(
        ai_errors.len(),
        14,
        "expected 14 vfs.invalid_enemy_ai errors (ChancePct>100, empty RandomChoice, empty AllOf, nested hp_pct=0, empty EnemyPresent, empty OnTechHit, empty Sequence, empty ModifyStats, ReviveAlly hp_pct>100 + fixed_hp=0, empty Cycle, HpBelow hp=0, missing EnemyAbsent, missing OnTechHit), got:\n{}",
        bad_report.format_human()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bottom_blank_rows_validates_bounds_and_supports_overlay_patches() {
    let root_dir = temp_dir("blank-rows-root");
    let overlay_dir = temp_dir("blank-rows-overlay");
    scaffold_pack(
        &root_dir,
        &ScaffoldOptions {
            id: "blank_root".to_string(),
            name: "Blank Root".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold root pack");

    let map_path = root_dir.join("maps/opening_clearing.json");
    let mut map: MapDef =
        serde_json::from_str(&fs::read_to_string(&map_path).expect("read scaffold map"))
            .expect("parse scaffold map");
    assert_eq!(map.bottom_blank_rows, 0);

    // Opt-in 13 rows validates cleanly on the root pack.
    map.bottom_blank_rows = 13;
    fs::write(&map_path, serde_json::to_string_pretty(&map).unwrap()).unwrap();
    let ok_report = validate_packs([&root_dir]);
    assert!(ok_report.is_ok(), "{}", ok_report.format_human());
    let db = ContentStack::mount([&root_dir])
        .expect("mount root")
        .load_database()
        .expect("load root db");
    assert_eq!(db.maps["opening_clearing"].bottom_blank_rows, 13);

    // Overlay sparse patch can reset bottom_blank_rows back to 0.
    scaffold_pack(
        &overlay_dir,
        &ScaffoldOptions {
            id: "blank_override".to_string(),
            name: "Blank Override".to_string(),
            author: "Tester".to_string(),
            total_conversion: false,
            dependency: Some("blank_root".to_string()),
            schemas_rel_path: None,
        },
    )
    .expect("scaffold overlay pack");
    let patch_path = overlay_dir.join("patches/maps/opening_clearing.json");
    fs::create_dir_all(patch_path.parent().unwrap()).unwrap();
    fs::write(&patch_path, r#"{ "bottom_blank_rows": 0 }"#).unwrap();
    let overlay_report = validate_packs([&root_dir, &overlay_dir]);
    assert!(overlay_report.is_ok(), "{}", overlay_report.format_human());
    let patched_db = ContentStack::mount([&root_dir, &overlay_dir])
        .expect("mount overlay")
        .load_database()
        .expect("load patched db");
    assert_eq!(patched_db.maps["opening_clearing"].bottom_blank_rows, 0);

    // Value >= 224 fails both strict validate_packs and ContentStack::load_database.
    map.bottom_blank_rows = 224;
    fs::write(&map_path, serde_json::to_string_pretty(&map).unwrap()).unwrap();
    let bad_report = validate_packs([&root_dir]);
    assert!(
        bad_report
            .diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Error && d.code == "vfs.invalid_map_config"),
        "expected vfs.invalid_map_config error, got:\n{}",
        bad_report.format_human()
    );
    let err = ContentStack::mount([&root_dir])
        .expect("mount invalid root")
        .load_database()
        .expect_err("reject bottom_blank_rows >= 224");
    assert!(matches!(
        err,
        ContentError::InvalidBottomBlankRows {
            rows: 224,
            max: 223,
            ..
        }
    ));

    let _ = fs::remove_dir_all(&root_dir);
    let _ = fs::remove_dir_all(&overlay_dir);
}

#[path = "validate_and_scaffold/tile_copy.rs"]
mod tile_copy;
