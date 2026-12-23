use super::*;

#[test]
fn parses_conditional_handler_script() {
    let src = r#"
        # Sandbox greeting script
        handler activate("clockmaker") {
            if flag("met_clockmaker") {
                say("clockmaker.again")
            } else {
                say("clockmaker.greeting")
                set_flag("met_clockmaker", true)
                give_item("item.brass_key", 1)
            }
        }
    "#;

    let program = ScriptProgram::parse(src).expect("valid script");
    let ops = program
        .handler(&ScriptHandlerKind::Activate, "clockmaker")
        .expect("activate handler");
    assert_eq!(ops.len(), 1);
    assert!(matches!(
        ops[0],
        ScriptOp::If {
            condition: ScriptCondition::Flag(_),
            negated: false,
            ..
        }
    ));
}

#[test]
fn parses_extended_cutscene_and_negated_flag_commands() {
    let src = r#"
        handler touch("welcome_mat") {
            if not flag("fairground_visited") {
                set_flag("fairground_visited", true)
                camera_pan(18, 7, 30)
                say("fairground.welcome")
                camera_reset(20)
            }
        }

        handler activate("tinkerer") {
            face_player("right")
            face_actor("tinkerer", "left")
            move_actor("tinkerer", 9, 7)
            move_actor("tinkerer", 10, 7, 32)
            move_player(8, 7)
            move_player(9, 7, 16)
            set_actor_visible("tinkerer", false)
            add_party("hero.tinkerer")
            remove_party("hero.tinkerer")
            play_sfx("sfx.join_chime")
            portal_effect(45)
            fade_screen(100, 15)
            wait(10)
            start_battle("fairground_beetles", "enemy.clockwork_beetle", "enemy.clockwork_beetle")
            open_shop("shop.armory")
        }
    "#;

    let program = ScriptProgram::parse(src).expect("valid extended script");
    assert_eq!(program.handlers().len(), 2);

    let touch = program
        .handler(&ScriptHandlerKind::Touch, "welcome_mat")
        .expect("touch handler");
    assert!(matches!(
        touch[0],
        ScriptOp::If {
            condition: ScriptCondition::Flag(_),
            negated: true,
            ..
        }
    ));

    let act = program
        .handler(&ScriptHandlerKind::Activate, "tinkerer")
        .expect("activate handler");
    assert_eq!(
        act,
        &[
            ScriptOp::FacePlayer {
                facing: "right".to_string()
            },
            ScriptOp::FaceActor {
                actor_id: "tinkerer".to_string(),
                facing: "left".to_string()
            },
            ScriptOp::MoveActor {
                actor_id: "tinkerer".to_string(),
                tile_x: 9,
                tile_y: 7,
                speed_subpx: 24,
            },
            ScriptOp::MoveActor {
                actor_id: "tinkerer".to_string(),
                tile_x: 10,
                tile_y: 7,
                speed_subpx: 32,
            },
            ScriptOp::MovePlayer {
                tile_x: 8,
                tile_y: 7,
                speed_subpx: 24,
            },
            ScriptOp::MovePlayer {
                tile_x: 9,
                tile_y: 7,
                speed_subpx: 16,
            },
            ScriptOp::SetActorVisible {
                actor_id: "tinkerer".to_string(),
                visible: false,
            },
            ScriptOp::AddParty {
                character_id: "hero.tinkerer".to_string()
            },
            ScriptOp::RemoveParty {
                character_id: "hero.tinkerer".to_string()
            },
            ScriptOp::PlaySfx {
                sfx_id: "sfx.join_chime".to_string()
            },
            ScriptOp::PortalEffect { ticks: 45 },
            ScriptOp::FadeScreen {
                alpha_pct: 100,
                ticks: 15,
                color: [0, 0, 0],
            },
            ScriptOp::Wait { ticks: 10 },
            ScriptOp::StartBattle {
                encounter_id: "fairground_beetles".to_string(),
                enemies: vec![
                    "enemy.clockwork_beetle".to_string(),
                    "enemy.clockwork_beetle".to_string(),
                ],
            },
            ScriptOp::OpenShop {
                shop_id: "shop.armory".to_string(),
            },
        ]
    );
}

#[test]
fn field_battle_preserves_priority_and_allows_shared_slots_and_enemies() {
    let program = ScriptProgram::parse(
        r#"
        handler init("grove") {
            start_field_battle("swarm", "west", "bee", 7, "east", "bee", 7, "center", "moth", 0)
        }
    "#,
    )
    .unwrap();
    let ops = program.handler(&ScriptHandlerKind::Init, "grove").unwrap();
    let [
        ScriptOp::StartFieldBattle {
            encounter_id,
            candidates,
            removed_slots: None,
        },
    ] = ops
    else {
        panic!("expected one field battle, got {ops:?}");
    };
    assert_eq!(encounter_id, "swarm");
    assert_eq!(
        candidates
            .iter()
            .map(|c| (c.actor_id.as_str(), c.enemy_id.as_str(), c.slot))
            .collect::<Vec<_>>(),
        [
            ("west", "bee", 7),
            ("east", "bee", 7),
            ("center", "moth", 0)
        ]
    );
}

#[test]
fn field_battle_requires_complete_triples_unique_actors_and_decoded_slots() {
    for (args, reason) in [
        ("", "triples"),
        (r#""swarm""#, "triples"),
        (r#""swarm", "west", "bee""#, "triples"),
        (r#""swarm", "west", "bee", 0, "east""#, "triples"),
        (
            r#""swarm", "west", "bee", 0, "west", "moth", 1"#,
            "duplicate",
        ),
        (r#""swarm", "west", "bee", 8"#, "0..=7"),
        (r#""swarm", "west", "bee", 1, removed_slots=2"#, "quoted"),
        (
            r#""swarm", "west", "bee", 1, removed_slots="""#,
            "variable name",
        ),
        (r#""swarm", removed_slots="mask""#, "triples"),
        (r#""swarm", "west", "bee", -1"#, "slot"),
        (r#""swarm", "west", "bee", "0""#, "slot"),
    ] {
        let src = format!("handler init(\"grove\") {{\nstart_field_battle({args})\n}}");
        let err = ScriptProgram::parse(&src).expect_err(args);
        assert!(err.to_string().contains(reason), "{args}: {err}");
    }
}

#[test]
fn field_battle_boot_and_diagnostics_check_each_candidate_on_bound_maps() {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::{
        ContentError, ContentStack, DiagnosticSeverity, ScaffoldOptions, scaffold_pack,
        validate_packs,
    };

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "pendulum-field-battle-{}-{nonce}",
        std::process::id()
    ));
    scaffold_pack(
        &dir,
        &ScaffoldOptions {
            id: "field_battle".into(),
            name: "Field battle".into(),
            author: "Tester".into(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .unwrap();
    fs::write(
        dir.join("data/enemies.json"),
        r#"{
        "enemy.bee": {
            "name": "Bee", "sprite": "sprites/bee",
            "stats": {
                "hp": 1, "mp": 0, "power": 1, "speed": 1,
                "magic": 0, "defense": 1, "magic_defense": 1
            },
            "exp": 1, "gold": 0, "tech_points": 0
        }
    }"#,
    )
    .unwrap();
    fs::write(
        dir.join("scripts/unbound.script"),
        r#"handler init("other_map") {
            start_field_battle("solo", "other_actor", "enemy.bee", 7)
        }"#,
    )
    .unwrap();
    let path = dir.join("scripts/opening_clearing.script");
    let boot = || ContentStack::mount([&dir]).unwrap().load_database();
    let write_battle = |actor: &str, enemy: &str| {
        let line = format!(
            r#"    start_field_battle("swarm", "guide", "enemy.bee", 0, "{actor}", "{enemy}", 0)"#
        );
        let source = format!(
            r#"handler init("opening_clearing") {{
  if flag("met_guide") {{
{line}
  }}
}}"#
        );
        fs::write(&path, source).unwrap();
        line
    };

    write_battle("shrine", "enemy.bee");
    boot().expect("two actors can share an enemy and slot");
    let report = validate_packs([&dir]);
    assert!(report.is_ok(), "{}", report.format_human());

    for (actor, enemy, code, missing) in [
        ("shrin", "enemy.bee", "script.missing_actor", "\"shrin\""),
        ("shrine", "enemy.be", "script.missing_enemy", "\"enemy.be\""),
    ] {
        let line = write_battle(actor, enemy);
        let report = validate_packs([&dir]);
        let err = boot().expect_err("missing candidate reference");
        assert!(
            matches!(&err, ContentError::MissingFieldActor { actor, .. } if actor == "shrin")
                || matches!(&err, ContentError::MissingEnemy { enemy, .. } if enemy == "enemy.be"),
            "{err}"
        );
        assert_eq!(report.error_count(), 1, "{}", report.format_human());
        let diag = report
            .diagnostics
            .iter()
            .find(|d| d.severity == DiagnosticSeverity::Error)
            .unwrap();
        assert_eq!(diag.code, code);
        assert_eq!(diag.message, err.to_string());
        assert_eq!(diag.line, Some(3));
        assert_eq!(diag.column, Some(line.find(missing).unwrap() + 1));
        assert_eq!(diag.span_len, missing.len());
    }
    fs::write(
        &path,
        r#"handler init("opening_clearing") {
        start_field_battle("swarm", "guide", "enemy.bee", 0, removed_slots = "rom_7f0123")
        if flag("rom_7f0123_b0") {
            give_gold(1)
        }
    }"#,
    )
    .unwrap();
    let report = validate_packs([&dir]);
    assert!(report.is_ok(), "{}", report.format_human());
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.code == "script.unknown_flag")
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rejects_invalid_arguments_and_unclosed_blocks() {
    let zero_actor_speed = r#"
        handler activate("npc") {
            move_actor("npc", 4, 5, 0)
        }
    "#;
    assert!(ScriptProgram::parse(zero_actor_speed).is_err());

    let zero_player_speed = r#"
        handler activate("npc") {
            move_player(4, 5, 0)
        }
    "#;
    assert!(ScriptProgram::parse(zero_player_speed).is_err());

    let bad_facing = r#"
        handler activate("npc") {
            face_actor("npc", "north")
        }
    "#;
    assert!(ScriptProgram::parse(bad_facing).is_err());

    let bad_fade = r#"
        handler activate("npc") {
            fade_screen(101, 10)
        }
    "#;
    assert!(ScriptProgram::parse(bad_fade).is_err());

    let too_few_battle_args = r#"
        handler activate("npc") {
            start_battle("solo")
        }
    "#;
    assert!(ScriptProgram::parse(too_few_battle_args).is_err());

    let too_many_battle_args = r#"
        handler activate("npc") {
            start_battle("crowd", "e1", "e2", "e3", "e4", "e5")
        }
    "#;
    assert!(ScriptProgram::parse(too_many_battle_args).is_err());

    let unclosed = r#"
        handler activate("npc") {
            say("hello")
    "#;
    assert!(ScriptProgram::parse(unclosed).is_err());

    let one_option = r#"
        handler activate("npc") {
            choice("prompt") {
                option("Only one") {
                    say("a")
                }
            }
        }
    "#;
    let one_err = ScriptProgram::parse(one_option).expect_err("1 option must fail");
    assert!(one_err.to_string().contains("requires 2..=8"), "{one_err}");

    let nine_body: String = (1..=9)
        .map(|i| format!("option(\"{i}\") {{\n say(\"a\")\n}}"))
        .collect::<Vec<_>>()
        .join("\n");
    let nine_options =
        format!("handler activate(\"npc\") {{\n choice(\"prompt\") {{\n{nine_body}\n}}\n}}");
    let nine_err = ScriptProgram::parse(&nine_options).expect_err("9 options must fail");
    assert!(
        nine_err.to_string().contains("requires 2..=8"),
        "{nine_err}"
    );

    let empty_option_label = r#"
        handler activate("npc") {
            choice("prompt") {
                option("   ") {
                    say("a")
                }
                option("No") {
                    say("b")
                }
            }
        }
    "#;
    let empty_err = ScriptProgram::parse(empty_option_label).expect_err("empty label must fail");
    assert!(
        empty_err.to_string().contains("must not be empty"),
        "{empty_err}"
    );

    let bad_fade_argc = r#"
        handler activate("npc") {
            fade_screen(100, 10, 255)
        }
    "#;
    let fade_err = ScriptProgram::parse(bad_fade_argc).expect_err("bad fade argc must fail");
    assert!(
        fade_err.to_string().contains("expects 2 or 5"),
        "{fade_err}"
    );

    let zero_has_item = r#"
        handler activate("npc") {
            if has_item("item.tonic", 0) {
                say("a")
            }
        }
    "#;
    let item_err = ScriptProgram::parse(zero_has_item).expect_err("zero has_item must fail");
    assert!(
        item_err.to_string().contains("min_count must be >= 1"),
        "{item_err}"
    );

    let unknown_cond = r#"
        handler activate("npc") {
            if unknown_pred("x") {
                say("a")
            }
        }
    "#;
    let cond_err = ScriptProgram::parse(unknown_cond).expect_err("unknown condition must fail");
    assert!(
        cond_err.to_string().contains("unsupported `if` condition"),
        "{cond_err}"
    );
}

#[test]
fn parses_campaign_choices_conditions_economy_shake_and_era_commands() {
    let src = r#"
        handler activate("chronokeeper") {
            if era("era.clockwork_present") {
                stop_music()
                fade_screen(80, 12, 240, 248, 255)
                screen_shake(4, 24)
                choice("keeper.menu") {
                    option("Rest at inn (10 GP)") {
                        if has_gold(10) {
                            take_gold(10)
                            heal_party()
                        } else {
                            say("keeper.broke")
                        }
                    }
                    option("Pass brass key") {
                        if has_item("item.brass_key", 1) {
                            take_item("item.brass_key", 1)
                            give_gold(50)
                        }
                    }
                    option("Send Kael ahead") {
                        if not in_party("hero.warden") {
                            add_party("hero.warden")
                        }
                        set_party_leader("hero.warden")
                        set_era("era.aether_horizon")
                        travel_era("era.aether_horizon", "skyward_isle")
                    }
                }
            }
        }
    "#;

    let program = ScriptProgram::parse(src).expect("valid campaign script");
    let ops = program
        .handler(&ScriptHandlerKind::Activate, "chronokeeper")
        .expect("chronokeeper handler");
    assert_eq!(ops.len(), 1);
    let ScriptOp::If {
        condition: ScriptCondition::Era(era_id),
        negated: false,
        then_ops,
        else_ops,
    } = &ops[0]
    else {
        panic!("expected outer era if");
    };
    assert_eq!(era_id, "era.clockwork_present");
    assert!(else_ops.is_empty());
    assert_eq!(then_ops[0], ScriptOp::StopMusic);
    assert_eq!(
        then_ops[1],
        ScriptOp::FadeScreen {
            alpha_pct: 80,
            ticks: 12,
            color: [240, 248, 255],
        }
    );
    assert_eq!(
        then_ops[2],
        ScriptOp::ScreenShake {
            intensity_px: 4,
            ticks: 24,
        }
    );
    let ScriptOp::Choice {
        dialogue_id,
        options,
    } = &then_ops[3]
    else {
        panic!("expected choice op");
    };
    assert_eq!(dialogue_id, "keeper.menu");
    assert_eq!(options.len(), 3);
    assert_eq!(options[0].label, "Rest at inn (10 GP)");
    assert_eq!(options[1].label, "Pass brass key");
    assert_eq!(options[2].label, "Send Kael ahead");
    assert!(matches!(
        &options[0].ops[0],
        ScriptOp::If {
            condition: ScriptCondition::HasGold(10),
            then_ops,
            ..
        } if then_ops == &[ScriptOp::TakeGold { amount: 10 }, ScriptOp::HealParty]
    ));
    assert!(matches!(
        &options[1].ops[0],
        ScriptOp::If {
            condition: ScriptCondition::HasItem { item_id, min_count: 1 },
            then_ops,
            ..
        } if item_id == "item.brass_key"
            && then_ops == &[
                ScriptOp::TakeItem { item_id: "item.brass_key".to_string(), count: 1 },
                ScriptOp::GiveGold { amount: 50 },
            ]
    ));
    assert_eq!(
        options[2].ops[1],
        ScriptOp::SetPartyLeader {
            character_id: "hero.warden".to_string()
        }
    );
    assert_eq!(
        options[2].ops[2],
        ScriptOp::SetEra {
            era_id: "era.aether_horizon".to_string()
        }
    );
    assert_eq!(
        options[2].ops[3],
        ScriptOp::TravelEra {
            era_id: "era.aether_horizon".to_string(),
            spawn_id: Some("skyward_isle".to_string()),
        }
    );
}

#[test]
fn parses_start_minigame_and_rejects_invalid_invocations() {
    let src = r#"
        handler activate("host") {
            choice("host.prompt") {
                option("Play") {
                    start_minigame("minigame.pendulum_bell")
                }
                option("Skip") {
                    if flag("won_bell") {
                        start_minigame("minigame.brass_sprint")
                    }
                }
            }
        }
    "#;
    let prog = ScriptProgram::parse(src).expect("parse start_minigame script");
    let ops = prog
        .handler(&ScriptHandlerKind::Activate, "host")
        .expect("activate host");
    let ScriptOp::Choice { options, .. } = &ops[0] else {
        panic!("expected choice");
    };
    assert_eq!(
        options[0].ops,
        vec![ScriptOp::StartMinigame {
            minigame_id: "minigame.pendulum_bell".to_string(),
        }]
    );
    assert!(matches!(
        &options[1].ops[0],
        ScriptOp::If { then_ops, .. } if then_ops == &[ScriptOp::StartMinigame {
            minigame_id: "minigame.brass_sprint".to_string(),
        }]
    ));

    let bad_argc = r#"
        handler activate("host") {
            start_minigame()
        }
    "#;
    let err = ScriptProgram::parse(bad_argc).expect_err("reject missing arg");
    assert!(err.to_string().contains("expects 1 argument(s)"), "{err}");

    let unquoted = r#"
        handler activate("host") {
            start_minigame(minigame.pendulum_bell)
        }
    "#;
    let err = ScriptProgram::parse(unquoted).expect_err("reject unquoted id");
    assert!(err.to_string().contains("expected quoted string"), "{err}");
}

#[test]
fn parses_trigger_ending_optional_id_and_rejects_invalid_invocations() {
    let src = r#"
        handler activate("altar") {
            trigger_ending()
            trigger_ending("ending.true_resonance")
        }
    "#;
    let prog = ScriptProgram::parse(src).expect("parse trigger_ending");
    let ops = prog
        .handler(&ScriptHandlerKind::Activate, "altar")
        .expect("activate altar");
    assert_eq!(
        ops,
        &[
            ScriptOp::TriggerEnding { ending_id: None },
            ScriptOp::TriggerEnding {
                ending_id: Some("ending.true_resonance".to_string())
            },
        ]
    );

    let extra_args = r#"
        handler activate("altar") {
            trigger_ending("ending.a", "ending.b")
        }
    "#;
    let err = ScriptProgram::parse(extra_args).expect_err("reject extra args");
    assert!(
        err.to_string().contains("expects 0..=1 argument(s)"),
        "{err}"
    );

    let unquoted = r#"
        handler activate("altar") {
            trigger_ending(ending.true_resonance)
        }
    "#;
    let err = ScriptProgram::parse(unquoted).expect_err("reject unquoted ending id");
    assert!(err.to_string().contains("expected quoted string"), "{err}");
}

#[test]
fn collects_multiple_script_errors_with_spans_and_typo_suggestions() {
    let src = concat!(
        "handler activate(\"guide\") {\n",
        "  sayy(\"intro.café\")\n",
        "  if flg(\"met_guide\") {\n",
        "    set_flg(\"met_guide\", true)\n",
        "  }\n",
        "  face_player(\"lft\")\n",
        "}\n",
        "\n",
        "handler activate(\"second\") {\n",
        "  give_item(\"item.dew\", 1)\n",
        "  say(unquoted_id)\n",
        "}\n",
    );

    let (program, diags) =
        ScriptProgram::parse_with_diagnostics(src, Some(Path::new("intro.script")));
    assert!(program.is_none());
    assert_eq!(
        diags.len(),
        5,
        "expected all 5 errors across both handlers: {diags:#?}"
    );

    // Line 2: unknown command `sayy` at column 3, span_len 4, suggests `say`
    assert_eq!(diags[0].code, "script.unknown_command");
    assert_eq!(diags[0].line, Some(2));
    assert_eq!(diags[0].column, Some(3));
    assert_eq!(diags[0].span_len, 4);
    assert_eq!(diags[0].suggestion.as_deref(), Some("did you mean `say`?"));
    assert_eq!(diags[0].file.as_deref(), Some(Path::new("intro.script")));

    // Line 3: unknown `if` condition `flg` at column 6, span_len 3, suggests `flag`
    assert_eq!(diags[1].line, Some(3));
    assert_eq!(diags[1].column, Some(6));
    assert_eq!(diags[1].span_len, 3);
    assert_eq!(diags[1].suggestion.as_deref(), Some("did you mean `flag`?"));

    // Line 4: unknown command `set_flg` inside `if` block still recovered and reported
    assert_eq!(diags[2].code, "script.unknown_command");
    assert_eq!(diags[2].line, Some(4));
    assert_eq!(diags[2].column, Some(5));
    assert_eq!(diags[2].span_len, 7);
    assert_eq!(
        diags[2].suggestion.as_deref(),
        Some("did you mean `set_flag`?")
    );

    // Line 6: invalid facing `"lft"` suggests `left`
    assert_eq!(diags[3].line, Some(6));
    assert_eq!(diags[3].column, Some(15));
    assert_eq!(diags[3].span_len, 5);
    assert_eq!(diags[3].suggestion.as_deref(), Some("did you mean `left`?"));

    // Line 11: unquoted argument in second handler suggests quoting
    assert_eq!(diags[4].line, Some(11));
    assert_eq!(diags[4].column, Some(7));
    assert_eq!(diags[4].span_len, 11);
    assert!(
        diags[4].format_human().contains("^^^^^^^^^^^"),
        "expected formatted caret snippet:\n{}",
        diags[4].format_human()
    );
}

#[test]
fn reports_unclosed_blocks_at_opening_line_and_handles_utf8_indents() {
    let unclosed_src = concat!(
        "handler init(\"map\") {\n",
        "  say(\"étoile\")\n",
        "  if flag(\"ready\") {\n",
        "    say(\"ready\")\n",
        "\n",
        "handler activate(\"npc\") {\n",
        "  face_player(\"north\")\n",
        "}\n",
    );

    let parsed = parse_spanned_with_diagnostics(unclosed_src, Some(Path::new("nested.script")));
    assert!(parsed.program.is_none());
    assert!(
        parsed
            .diagnostics
            .iter()
            .any(|d| d.line == Some(3) && d.message.contains("unclosed `if` block")),
        "expected unclosed `if` block pointing to opening line 3: {:#?}",
        parsed.diagnostics
    );
    assert!(
        parsed
            .diagnostics
            .iter()
            .any(|d| d.line == Some(1) && d.message.contains("unclosed handler block")),
        "expected unclosed handler block pointing to opening line 1: {:#?}",
        parsed.diagnostics
    );
    assert!(
        parsed
            .diagnostics
            .iter()
            .any(|d| d.line == Some(7) && d.message.contains("expected facing")),
        "expected error inside second handler after recovery: {:#?}",
        parsed.diagnostics
    );
    // Spanned AST should still capture valid `say("étoile")` and `say("ready")` for cross-ref checks.
    let init_ops = parsed
        .spanned_handlers
        .get(&(ScriptHandlerKind::Init, "map".to_string()))
        .expect("recovered init handler");
    assert_eq!(init_ops.len(), 2);

    // Ensure formatting with UTF-8 string before a second column works cleanly without panicking.
    let utf8_err = "handler activate(\"npc\") {\n  move_actor(\"héro\", bad_x, 2)\n}\n";
    let (_, utf8_diags) = ScriptProgram::parse_with_diagnostics(utf8_err, None);
    assert_eq!(utf8_diags.len(), 1);
    // `  move_actor("héro", bad_x, 2)` -> `b` in `bad_x` is char col 22
    assert_eq!(utf8_diags[0].column, Some(22));
    assert_eq!(utf8_diags[0].span_len, 5);
    assert!(utf8_diags[0].format_human().contains("line 2:22"));
}

#[test]
fn parses_var_conditions_and_mutations_and_rejects_bad_operator() {
    let src = r#"
        handler init("room") {
            if var("rom_7f0000", "<", 6) {
                set_var("rom_7f0000", 6)
                add_var("counter", 2)
                sub_var("counter", 1)
                copy_var("copy", "counter")
                set_bits("mask", 12)
                clear_bits("mask", 4)
            } else {
                if not var_cmp("counter", ">=", "copy") {
                    set_var("counter", 0)
                }
            }
        }
    "#;
    let prog = ScriptProgram::parse(src).expect("parse var script");
    let ops = prog
        .handler(&ScriptHandlerKind::Init, "room")
        .expect("init handler");
    assert_eq!(ops.len(), 1);
    assert!(matches!(
        &ops[0],
        ScriptOp::If {
            condition: ScriptCondition::Var {
                name,
                op: VarCompareOp::Lt,
                value: 6
            },
            negated: false,
            ..
        } if name == "rom_7f0000"
    ));

    let bad_op = r#"
        handler init("room") {
            if var("rom_7f0000", "===", 6) {
                wait(1)
            }
        }
    "#;
    let (parsed, diags) = parse_with_diagnostics(bad_op, None);
    assert!(parsed.is_none());
    assert!(
        diags
            .iter()
            .any(|d| d.message.contains("unsupported comparison operator"))
    );
}

#[test]
fn parses_and_rejects_copy_tiles_syntax() {
    let valid = r#"
        handler init("room") {
            copy_tiles(19, 2, 9, 11, 19, 18, 15)
        }
    "#;
    let prog = ScriptProgram::parse(valid).expect("parse valid copy_tiles");
    assert_eq!(
        prog.handler(&ScriptHandlerKind::Init, "room"),
        Some(
            &[ScriptOp::CopyTiles(super::AppliedTileCopy {
                src_x: 19,
                src_y: 2,
                width: 9,
                height: 11,
                dst_x: 19,
                dst_y: 18,
                mask: 15,
            })][..]
        )
    );

    for bad in [
        "handler init(\"room\") {\n  copy_tiles(0, 0, 0, 1, 0, 0, 1)\n}\n",
        "handler init(\"room\") {\n  copy_tiles(0, 0, 1, 0, 0, 0, 1)\n}\n",
        "handler init(\"room\") {\n  copy_tiles(0, 0, 1, 1, 0, 0, 0)\n}\n",
        "handler init(\"room\") {\n  copy_tiles(0, 0, 1, 1, 0, 0, 16)\n}\n",
        "handler init(\"room\") {\n  copy_tiles(0, 0, 1, 1, 0, 0)\n}\n",
    ] {
        assert!(
            ScriptProgram::parse(bad).is_err(),
            "expected syntax error for:\n{bad}"
        );
    }
}

#[test]
fn parses_set_actor_sprite_command() {
    let prog = ScriptProgram::parse(
        r#"
        handler init("room") {
            set_actor_sprite("bed", "npc_150")
        }
    "#,
    )
    .expect("parse set_actor_sprite");
    assert_eq!(
        prog.handler(&ScriptHandlerKind::Init, "room"),
        Some(
            &[ScriptOp::SetActorSprite {
                actor_id: "bed".to_string(),
                sprite_id: "npc_150".to_string(),
            }][..]
        )
    );
}

#[test]
fn unknown_input_condition_emits_diagnostic_with_suggestion() {
    let (prog, diags) = ScriptProgram::parse_with_diagnostics(
        r#"
        handler init("room") {
            if input_pressed("confrm") {
                heal_party()
            }
        }
    "#,
        Some(Path::new("scripts/room.script")),
    );
    assert!(prog.is_none(), "unknown input must reject parse");
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].code, "script.unknown_input");
    assert_eq!(
        diags[0].suggestion.as_deref(),
        Some("did you mean `\"confirm\"`?")
    );
}

#[test]
fn every_known_script_command_condition_and_input_is_documented_in_modding_md() {
    let modding_md = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/MODDING.md"),
    )
    .expect("read docs/MODDING.md");

    for cmd in super::KNOWN_COMMANDS {
        let needle = format!("`{cmd}(");
        assert!(
            modding_md.contains(&needle),
            "script command `{cmd}` is missing from docs/MODDING.md (expected `{needle}`)"
        );
    }
    for cond in super::KNOWN_CONDITIONS {
        let needle = format!("`{cond}(");
        assert!(
            modding_md.contains(&needle),
            "script condition `{cond}` is missing from docs/MODDING.md (expected `{needle}`)"
        );
    }
    for input in super::KNOWN_SCRIPT_INPUTS {
        let needle = format!("`\"{input}\"`");
        assert!(
            modding_md.contains(&needle),
            "script input `{input}` is missing from docs/MODDING.md (expected `{needle}`)"
        );
    }
}
