use std::collections::BTreeMap;

use pendulum_core::{
    AppliedTileCopy, ScriptCondition, ScriptHandlerKind, ScriptOp, ScriptProgram, VarCompareOp,
};

use super::*;

fn flag_cond(off: u16, bit: u8) -> CondExpr {
    CondExpr::Flag {
        name: format!("rom_7f{off:04x}_b{bit}"),
        key: StateKey::RomGlobalBit(off, bit),
    }
}

fn var_eq_cond(idx: u8, value: u16) -> CondExpr {
    CondExpr::Var {
        name: format!("rom_7f02_{idx:02x}"),
        key: StateKey::RomLocal(idx),
        op: "==",
        value,
    }
}

fn set_flag_stmt(off: u16, bit: u8, val: bool) -> Stmt {
    let name = format!("rom_7f{off:04x}_b{bit}");
    Stmt::Leaf(LeafStmt::sync_state(
        format!("set_flag(\"{name}\", {val})"),
        Vec::new(),
        vec![StateKey::RomGlobalBit(off, bit)],
        Some(name),
    ))
}

fn set_local_stmt(idx: u8, val: u16) -> Stmt {
    Stmt::Leaf(LeafStmt::sync_state(
        format!("set_var(\"rom_7f02_{idx:02x}\", {val})"),
        Vec::new(),
        vec![StateKey::RomLocal(idx)],
        None,
    ))
}

fn copy_tiles_stmt(copy: AppliedTileCopy) -> Stmt {
    Stmt::Leaf(LeafStmt::copy_tiles(format!(
        "copy_tiles({}, {}, {}, {}, {}, {}, {})",
        copy.src_x, copy.src_y, copy.width, copy.height, copy.dst_x, copy.dst_y, copy.mask,
    )))
}

const DEFAULT_SLOT1_COPY: AppliedTileCopy = AppliedTileCopy {
    src_x: 2,
    src_y: 2,
    width: 1,
    height: 1,
    dst_x: 6,
    dst_y: 6,
    mask: 11,
};

fn blocked_audit(reason: Slot1HoistBlockReason) -> TileCopyImportAudit {
    TileCopyImportAudit {
        obj00_slot1_hoist_blocked: 1,
        obj00_slot1_hoist_block_reasons: BTreeMap::from([(reason, 1)]),
        ..TileCopyImportAudit::default()
    }
}

fn parse_init_ops(stmts: &[Stmt]) -> Vec<ScriptOp> {
    let mut body = Vec::new();
    render_stmts(stmts, 1, &mut body);
    let source = format!("handler init(\"loc_000\") {{\n{}\n}}\n", body.join("\n"));
    let program = ScriptProgram::parse(&source).expect("rendered init script parses cleanly");
    assert_eq!(program.handlers().len(), 1);
    program
        .handler(&ScriptHandlerKind::Init, "loc_000")
        .expect("init handler present")
        .to_vec()
}

#[test]
fn state_key_distinguishes_distinct_bits_and_aliases_whole_byte() {
    assert!(!StateKey::RomGlobalBit(0x0020, 0).conflicts_with(StateKey::RomGlobalBit(0x0020, 1)));
    assert!(StateKey::RomGlobalBit(0x0020, 3).conflicts_with(StateKey::RomGlobalByte(0x0020)));
    assert!(StateKey::RomGlobalByte(0x0020).conflicts_with(StateKey::RomGlobalBit(0x0020, 7)));
    assert!(!StateKey::RomGlobalByte(0x0020).conflicts_with(StateKey::RomGlobalByte(0x0021)));
    assert!(StateKey::RomLocal(4).conflicts_with(StateKey::RomLocal(4)));
    assert!(!StateKey::RomLocal(4).conflicts_with(StateKey::RomLocal(5)));
}

#[test]
fn partition_keeps_sync_prefix_yield_free_and_respects_war_and_barriers() {
    let empty_fx = EffectSummary::default();
    let empty_reads = BTreeSet::new();

    // WAR conflict: `set_flag(b0, false)` must NOT hoist ahead of `if flag(b0) { wait(5) }`,
    // while independent `set_flag(b1, true)` CAN hoist into sync before slot1.
    let wait_5 = Stmt::Leaf(LeafStmt::wait("wait(5)".to_string(), 5));
    let wait_if = Stmt::If {
        cond: flag_cond(0x0020, 0),
        then_body: vec![wait_5.clone()],
        else_body: Vec::new(),
    };
    let set_b1 = set_flag_stmt(0x0020, 1, true);
    let clear_b0 = set_flag_stmt(0x0020, 0, false);
    let pre = vec![wait_if.clone(), set_b1.clone(), clear_b0.clone()];
    let (sync, deferred, def_fx) = partition_handler(pre, &empty_fx, &empty_reads);
    assert!(!contains_non_sync(&sync));
    assert_eq!(sync, vec![set_b1]);
    assert_eq!(deferred, vec![wait_if, clear_b0.clone()]);
    assert!(def_fx.has_any);
    assert!(def_fx.has_non_sync);
    assert!(!def_fx.has_barrier);
    assert!(def_fx.has_timeline_or_visual);
    assert!(def_fx.has_timed_presentation);
    assert!(def_fx.has_non_state);
    assert!(!def_fx.has_tile_copy);
    assert_eq!(
        def_fx.reads,
        BTreeSet::from([StateKey::RomGlobalBit(0x0020, 0)])
    );
    assert_eq!(
        def_fx.writes,
        BTreeSet::from([StateKey::RomGlobalBit(0x0020, 0)])
    );

    // Enclosing condition write after a yield stays deferred instead of invalidating the guard.
    let set_local_1 = set_local_stmt(0x04, 1);
    let guarded_post_yield = vec![Stmt::If {
        cond: flag_cond(0x0020, 0),
        then_body: vec![set_local_1.clone(), wait_5.clone(), clear_b0.clone()],
        else_body: Vec::new(),
    }];
    let (g_sync, g_def, g_def_fx) = partition_handler(guarded_post_yield, &empty_fx, &empty_reads);
    assert!(!contains_non_sync(&g_sync));
    assert_eq!(
        g_sync,
        vec![Stmt::If {
            cond: flag_cond(0x0020, 0),
            then_body: vec![set_local_1.clone()],
            else_body: Vec::new(),
        }]
    );
    assert_eq!(
        g_def,
        vec![Stmt::If {
            cond: flag_cond(0x0020, 0),
            then_body: vec![wait_5, clear_b0],
            else_body: Vec::new(),
        }]
    );
    assert!(g_def_fx.has_non_sync);
    assert!(!g_def_fx.has_barrier);
    assert_eq!(
        g_def_fx.reads,
        BTreeSet::from([StateKey::RomGlobalBit(0x0020, 0)])
    );
    assert_eq!(
        g_def_fx.writes,
        BTreeSet::from([StateKey::RomGlobalBit(0x0020, 0)])
    );

    // Barrier (`say`) prevents hoisting even an unrelated `set_var` after it.
    let barrier_pre = vec![
        Stmt::Leaf(LeafStmt::barrier(
            "say(\"dlg.f80000.000\")".to_string(),
            Vec::new(),
            Vec::new(),
        )),
        set_local_1.clone(),
    ];
    let (b_sync, b_def, b_def_fx) = partition_handler(barrier_pre.clone(), &empty_fx, &empty_reads);
    assert!(b_sync.is_empty());
    assert_eq!(b_def, barrier_pre);
    assert!(b_def_fx.has_barrier);
    assert!(b_def_fx.has_non_sync);
    assert!(b_def_fx.reads.is_empty());
    assert_eq!(b_def_fx.writes, BTreeSet::from([StateKey::RomLocal(0x04)]));

    // Maps without any `copy_tiles` in `init` undergo zero reordering.
    let no_copy = vec![
        Stmt::Leaf(LeafStmt::visual_timed("fade_screen(0, 15)".to_string(), 15)),
        set_local_1,
    ];
    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        Vec::new(),
        no_copy.clone(),
        Vec::new(),
        Vec::new(),
        &mut audit,
    );
    assert_eq!(assembled, no_copy);
    assert_eq!(audit, TileCopyImportAudit::default());
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::FadeScreen {
                alpha_pct: 0,
                ticks: 15,
                color: [0, 0, 0],
            },
            ScriptOp::SetVar {
                name: "rom_7f02_04".to_string(),
                value: 1,
            },
        ]
    );
}

#[test]
fn assemble_places_all_yields_after_slot1_without_breaking_same_actor_facing() {
    let move_actor = Stmt::Leaf(LeafStmt::actor_move(
        "move_actor(\"obj_01\", 6, 6, 256)".to_string(),
        "obj_01".to_string(),
    ));
    let face_actor = Stmt::Leaf(LeafStmt::actor_sync(
        "face_actor(\"obj_01\", \"left\")".to_string(),
        "obj_01".to_string(),
    ));
    let hide_actor = Stmt::Leaf(LeafStmt::actor_sync(
        "set_actor_visible(\"obj_01\", false)".to_string(),
        "obj_01".to_string(),
    ));
    let actor_init = vec![Stmt::If {
        cond: flag_cond(0x0020, 0),
        then_body: vec![move_actor.clone(), face_actor.clone()],
        else_body: vec![hide_actor.clone()],
    }];
    let slot1_copy = copy_tiles_stmt(DEFAULT_SLOT1_COPY);

    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        vec![actor_init],
        Vec::new(),
        vec![slot1_copy.clone()],
        Vec::new(),
        &mut audit,
    );

    assert_eq!(audit, TileCopyImportAudit::default());
    assert_eq!(
        assembled,
        vec![
            Stmt::If {
                cond: flag_cond(0x0020, 0).invert(),
                then_body: vec![hide_actor],
                else_body: Vec::new(),
            },
            slot1_copy,
            Stmt::If {
                cond: flag_cond(0x0020, 0),
                then_body: vec![move_actor, face_actor],
                else_body: Vec::new(),
            },
        ]
    );
    assert!(
        !contains_non_sync(&assembled[..1]),
        "no yielding op may precede slot1 copy_tiles"
    );
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::If {
                condition: ScriptCondition::Flag("rom_7f0020_b0".to_string()),
                negated: true,
                then_ops: vec![ScriptOp::SetActorVisible {
                    actor_id: "obj_01".to_string(),
                    visible: false,
                }],
                else_ops: Vec::new(),
            },
            ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY),
            ScriptOp::If {
                condition: ScriptCondition::Flag("rom_7f0020_b0".to_string()),
                negated: false,
                then_ops: vec![
                    ScriptOp::MoveActor {
                        actor_id: "obj_01".to_string(),
                        tile_x: 6,
                        tile_y: 6,
                        speed_subpx: 256,
                    },
                    ScriptOp::FaceActor {
                        actor_id: "obj_01".to_string(),
                        facing: "left".to_string(),
                    },
                ],
                else_ops: Vec::new(),
            },
        ]
    );
}

#[test]
fn assemble_does_not_split_self_mutating_cond_when_needed_by_slot1() {
    let pre = vec![Stmt::If {
        cond: flag_cond(0x0020, 0),
        then_body: vec![
            set_flag_stmt(0x0020, 0, false),
            Stmt::Leaf(LeafStmt::wait("wait(5)".to_string(), 5)),
            Stmt::Leaf(LeafStmt::sfx("play_sfx(\"sfx_then\")".to_string())),
        ],
        else_body: vec![
            Stmt::Leaf(LeafStmt::wait("wait(5)".to_string(), 5)),
            Stmt::Leaf(LeafStmt::sfx("play_sfx(\"sfx_else\")".to_string())),
        ],
    }];
    let slot1 = vec![Stmt::If {
        cond: flag_cond(0x0020, 0),
        then_body: vec![copy_tiles_stmt(DEFAULT_SLOT1_COPY)],
        else_body: Vec::new(),
    }];

    // Partitioning keeps the self-mutating conditional unsplit in deferred with its guard write.
    let (part_sync, part_def, part_def_fx) =
        partition_handler(pre.clone(), &EffectSummary::default(), &BTreeSet::new());
    assert!(part_sync.is_empty());
    assert_eq!(part_def, pre);
    assert!(part_def_fx.has_non_sync);
    assert!(!part_def_fx.has_barrier);
    assert_eq!(
        part_def_fx.reads,
        BTreeSet::from([StateKey::RomGlobalBit(0x0020, 0)])
    );
    assert_eq!(
        part_def_fx.writes,
        BTreeSet::from([StateKey::RomGlobalBit(0x0020, 0)])
    );

    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        Vec::new(),
        pre.clone(),
        slot1.clone(),
        Vec::new(),
        &mut audit,
    );

    let mut expected = pre;
    expected.extend(slot1);
    assert_eq!(assembled, expected);
    assert_eq!(
        audit,
        blocked_audit(Slot1HoistBlockReason::PreludeWriteReadBySlot1)
    );
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::If {
                condition: ScriptCondition::Flag("rom_7f0020_b0".to_string()),
                negated: false,
                then_ops: vec![
                    ScriptOp::SetFlag {
                        flag: "rom_7f0020_b0".to_string(),
                        value: false,
                    },
                    ScriptOp::Wait { ticks: 5 },
                    ScriptOp::PlaySfx {
                        sfx_id: "sfx_then".to_string(),
                    },
                ],
                else_ops: vec![
                    ScriptOp::Wait { ticks: 5 },
                    ScriptOp::PlaySfx {
                        sfx_id: "sfx_else".to_string(),
                    },
                ],
            },
            ScriptOp::If {
                condition: ScriptCondition::Flag("rom_7f0020_b0".to_string()),
                negated: false,
                then_ops: vec![ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY)],
                else_ops: Vec::new(),
            },
        ]
    );
}

#[test]
fn assemble_preserves_actor_move_before_pre_actor_face_and_guard_writes() {
    let actor_if = Stmt::If {
        cond: flag_cond(0x0020, 0),
        then_body: vec![Stmt::Leaf(LeafStmt::actor_move(
            "move_actor(\"obj_01\", 6, 2, 256)".to_string(),
            "obj_01".to_string(),
        ))],
        else_body: Vec::new(),
    };
    let clear_guard = set_flag_stmt(0x0020, 0, false);
    let pre_face = Stmt::Leaf(LeafStmt::actor_sync(
        "face_actor(\"obj_01\", \"up\")".to_string(),
        "obj_01".to_string(),
    ));
    let slot1_copy = copy_tiles_stmt(DEFAULT_SLOT1_COPY);

    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        vec![vec![actor_if.clone()]],
        vec![clear_guard.clone(), pre_face.clone()],
        vec![slot1_copy.clone()],
        Vec::new(),
        &mut audit,
    );

    assert_eq!(audit, TileCopyImportAudit::default());
    assert_eq!(assembled, vec![slot1_copy, actor_if, clear_guard, pre_face]);
    assert!(!contains_non_sync(&assembled[..1]));
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY),
            ScriptOp::If {
                condition: ScriptCondition::Flag("rom_7f0020_b0".to_string()),
                negated: false,
                then_ops: vec![ScriptOp::MoveActor {
                    actor_id: "obj_01".to_string(),
                    tile_x: 6,
                    tile_y: 2,
                    speed_subpx: 256,
                }],
                else_ops: Vec::new(),
            },
            ScriptOp::SetFlag {
                flag: "rom_7f0020_b0".to_string(),
                value: false,
            },
            ScriptOp::FaceActor {
                actor_id: "obj_01".to_string(),
                facing: "up".to_string(),
            },
        ]
    );
}

#[test]
fn assemble_preserves_barrier_trapped_slot1_dependency_and_local_liveness() {
    // Barrier-trapped prelude write read by slot1 must stay before slot1.
    let barrier_pre = vec![
        Stmt::Leaf(LeafStmt::barrier(
            "say(\"dlg.f80000.000\")".to_string(),
            Vec::new(),
            Vec::new(),
        )),
        set_local_stmt(0x04, 1),
    ];
    let dep_slot1 = vec![Stmt::If {
        cond: var_eq_cond(0x04, 1),
        then_body: vec![copy_tiles_stmt(DEFAULT_SLOT1_COPY)],
        else_body: Vec::new(),
    }];
    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        Vec::new(),
        barrier_pre.clone(),
        dep_slot1.clone(),
        Vec::new(),
        &mut audit,
    );
    let mut expected_barrier = barrier_pre;
    expected_barrier.extend(dep_slot1);
    assert_eq!(assembled, expected_barrier);
    assert_eq!(audit, blocked_audit(Slot1HoistBlockReason::PreludeBarrier));
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::Say {
                dialogue_id: "dlg.f80000.000".to_string(),
            },
            ScriptOp::SetVar {
                name: "rom_7f02_04".to_string(),
                value: 1,
            },
            ScriptOp::If {
                condition: ScriptCondition::Var {
                    name: "rom_7f02_04".to_string(),
                    op: VarCompareOp::Eq,
                    value: 1,
                },
                negated: false,
                then_ops: vec![ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY)],
                else_ops: Vec::new(),
            },
        ]
    );

    // Slot1 local scratch write must not clobber top-level pre_sync -> pre_deferred liveness.
    let liveness_pre = vec![
        set_local_stmt(0x04, 1),
        Stmt::Leaf(LeafStmt::wait("wait(5)".to_string(), 5)),
        Stmt::If {
            cond: var_eq_cond(0x04, 1),
            then_body: vec![Stmt::Leaf(LeafStmt::sfx(
                "play_sfx(\"sfx_01\")".to_string(),
            ))],
            else_body: Vec::new(),
        },
    ];
    let clobber_slot1 = vec![set_local_stmt(0x04, 9), copy_tiles_stmt(DEFAULT_SLOT1_COPY)];
    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        Vec::new(),
        liveness_pre.clone(),
        clobber_slot1.clone(),
        Vec::new(),
        &mut audit,
    );
    let mut expected_liveness = liveness_pre;
    expected_liveness.extend(clobber_slot1);
    assert_eq!(assembled, expected_liveness);
    assert_eq!(
        audit,
        blocked_audit(Slot1HoistBlockReason::Slot1WriteConflictsWithDeferred)
    );
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::SetVar {
                name: "rom_7f02_04".to_string(),
                value: 1,
            },
            ScriptOp::Wait { ticks: 5 },
            ScriptOp::If {
                condition: ScriptCondition::Var {
                    name: "rom_7f02_04".to_string(),
                    op: VarCompareOp::Eq,
                    value: 1,
                },
                negated: false,
                then_ops: vec![ScriptOp::PlaySfx {
                    sfx_id: "sfx_01".to_string(),
                }],
                else_ops: Vec::new(),
            },
            ScriptOp::SetVar {
                name: "rom_7f02_04".to_string(),
                value: 9,
            },
            ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY),
        ]
    );
}

#[test]
fn assemble_does_not_hoist_music_or_actor_visibility_across_wait() {
    let play_music = Stmt::Leaf(LeafStmt::music("play_music(\"track_01\")".to_string()));
    let show_actor = Stmt::Leaf(LeafStmt::actor_sync(
        "set_actor_visible(\"obj_01\", true)".to_string(),
        "obj_01".to_string(),
    ));
    let wait_60 = Stmt::Leaf(LeafStmt::wait("wait(60)".to_string(), 60));
    let stop_music = Stmt::Leaf(LeafStmt::music("stop_music()".to_string()));
    let hide_actor = Stmt::Leaf(LeafStmt::actor_sync(
        "set_actor_visible(\"obj_01\", false)".to_string(),
        "obj_01".to_string(),
    ));
    let slot1_copy = copy_tiles_stmt(DEFAULT_SLOT1_COPY);

    let pre = vec![
        play_music.clone(),
        show_actor.clone(),
        wait_60.clone(),
        stop_music.clone(),
        hide_actor.clone(),
    ];
    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        Vec::new(),
        pre,
        vec![slot1_copy.clone()],
        Vec::new(),
        &mut audit,
    );

    assert_eq!(audit, TileCopyImportAudit::default());
    assert_eq!(
        assembled,
        vec![
            play_music, show_actor, slot1_copy, wait_60, stop_music, hide_actor,
        ]
    );
    assert!(!contains_non_sync(&assembled[..3]));
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::PlayMusic {
                track_id: "track_01".to_string(),
            },
            ScriptOp::SetActorVisible {
                actor_id: "obj_01".to_string(),
                visible: true,
            },
            ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY),
            ScriptOp::Wait { ticks: 60 },
            ScriptOp::StopMusic,
            ScriptOp::SetActorVisible {
                actor_id: "obj_01".to_string(),
                visible: false,
            },
        ]
    );
}

#[test]
fn assemble_does_not_reorder_maps_without_slot1_copy_tiles() {
    let actor_init = vec![Stmt::Leaf(LeafStmt::actor_move(
        "move_actor(\"obj_01\", 6, 2, 256)".to_string(),
        "obj_01".to_string(),
    ))];
    let pre = vec![
        Stmt::Leaf(LeafStmt::actor_sync(
            "face_actor(\"obj_01\", \"up\")".to_string(),
            "obj_01".to_string(),
        )),
        Stmt::Leaf(LeafStmt::barrier(
            "say(\"dlg.f80000.000\")".to_string(),
            Vec::new(),
            Vec::new(),
        )),
        copy_tiles_stmt(DEFAULT_SLOT1_COPY),
    ];

    let mut expected = actor_init.clone();
    expected.extend(pre.clone());
    let mut audit = TileCopyImportAudit::default();
    let assembled =
        assemble_init_handler_audited(vec![actor_init], pre, Vec::new(), Vec::new(), &mut audit);
    assert_eq!(
        assembled, expected,
        "maps without obj0_slot1 copy_tiles must not be reordered"
    );
    assert_eq!(audit, TileCopyImportAudit::default());
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::MoveActor {
                actor_id: "obj_01".to_string(),
                tile_x: 6,
                tile_y: 2,
                speed_subpx: 256,
            },
            ScriptOp::FaceActor {
                actor_id: "obj_01".to_string(),
                facing: "up".to_string(),
            },
            ScriptOp::Say {
                dialogue_id: "dlg.f80000.000".to_string(),
            },
            ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY),
        ]
    );
}

#[test]
fn assemble_audits_blocked_slot1_hoists_and_preserves_original_order() {
    let slot1_copy = vec![copy_tiles_stmt(DEFAULT_SLOT1_COPY)];

    // 1. Unconditional warp barrier in obj0_pre prevents hoisting slot1 ahead of warp.
    let warp_pre = vec![Stmt::Leaf(LeafStmt::barrier(
        "warp(\"loc_001\", \"default\")".to_string(),
        Vec::new(),
        Vec::new(),
    ))];
    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        Vec::new(),
        warp_pre.clone(),
        slot1_copy.clone(),
        Vec::new(),
        &mut audit,
    );
    let mut expected = warp_pre;
    expected.extend(slot1_copy.clone());
    assert_eq!(assembled, expected);
    assert_eq!(audit, blocked_audit(Slot1HoistBlockReason::PreludeBarrier));
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::Warp {
                map_id: "loc_001".to_string(),
                spawn_id: "default".to_string(),
            },
            ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY),
        ]
    );

    // 2. Post-yield copy_tiles in obj0_pre must stay before slot1 copy_tiles.
    let pre_copy = AppliedTileCopy {
        src_x: 0,
        src_y: 0,
        width: 1,
        height: 1,
        dst_x: 6,
        dst_y: 6,
        mask: 11,
    };
    let deferred_copy_pre = vec![
        Stmt::Leaf(LeafStmt::wait("wait(10)".to_string(), 10)),
        copy_tiles_stmt(pre_copy),
    ];
    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        Vec::new(),
        deferred_copy_pre.clone(),
        slot1_copy.clone(),
        Vec::new(),
        &mut audit,
    );
    let mut expected = deferred_copy_pre;
    expected.extend(slot1_copy);
    assert_eq!(assembled, expected);
    assert_eq!(
        audit,
        blocked_audit(Slot1HoistBlockReason::DeferredTileCopy)
    );
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::Wait { ticks: 10 },
            ScriptOp::CopyTiles(pre_copy),
            ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY),
        ]
    );

    // 3. Self-mutating branch write read by slot1 fails closed with PreludeWriteReadBySlot1.
    let raw_pre = vec![Stmt::If {
        cond: flag_cond(0x0020, 0),
        then_body: vec![
            set_flag_stmt(0x0020, 0, false),
            Stmt::Leaf(LeafStmt::wait("wait(5)".to_string(), 5)),
        ],
        else_body: Vec::new(),
    }];
    let raw_slot1 = vec![Stmt::If {
        cond: flag_cond(0x0020, 0),
        then_body: vec![copy_tiles_stmt(DEFAULT_SLOT1_COPY)],
        else_body: Vec::new(),
    }];
    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        Vec::new(),
        raw_pre.clone(),
        raw_slot1.clone(),
        Vec::new(),
        &mut audit,
    );
    let mut expected = raw_pre;
    expected.extend(raw_slot1);
    assert_eq!(assembled, expected);
    assert_eq!(
        audit,
        blocked_audit(Slot1HoistBlockReason::PreludeWriteReadBySlot1)
    );
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::If {
                condition: ScriptCondition::Flag("rom_7f0020_b0".to_string()),
                negated: false,
                then_ops: vec![
                    ScriptOp::SetFlag {
                        flag: "rom_7f0020_b0".to_string(),
                        value: false,
                    },
                    ScriptOp::Wait { ticks: 5 },
                ],
                else_ops: Vec::new(),
            },
            ScriptOp::If {
                condition: ScriptCondition::Flag("rom_7f0020_b0".to_string()),
                negated: false,
                then_ops: vec![ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY)],
                else_ops: Vec::new(),
            },
        ]
    );

    // 4. Slot1 scratch-local write conflicting with default-0 deferred read fails closed.
    let default_zero_actor = vec![Stmt::If {
        cond: var_eq_cond(0x04, 0),
        then_body: vec![Stmt::Leaf(LeafStmt::actor_move(
            "move_actor(\"obj_01\", 6, 2, 256)".to_string(),
            "obj_01".to_string(),
        ))],
        else_body: Vec::new(),
    }];
    let clobber_slot1 = vec![set_local_stmt(0x04, 7), copy_tiles_stmt(DEFAULT_SLOT1_COPY)];
    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        vec![default_zero_actor.clone()],
        Vec::new(),
        clobber_slot1.clone(),
        Vec::new(),
        &mut audit,
    );
    let mut expected = default_zero_actor;
    expected.extend(clobber_slot1);
    assert_eq!(assembled, expected);
    assert_eq!(
        audit,
        blocked_audit(Slot1HoistBlockReason::Slot1WriteConflictsWithDeferred)
    );
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::If {
                condition: ScriptCondition::Var {
                    name: "rom_7f02_04".to_string(),
                    op: VarCompareOp::Eq,
                    value: 0,
                },
                negated: false,
                then_ops: vec![ScriptOp::MoveActor {
                    actor_id: "obj_01".to_string(),
                    tile_x: 6,
                    tile_y: 2,
                    speed_subpx: 256,
                }],
                else_ops: Vec::new(),
            },
            ScriptOp::SetVar {
                name: "rom_7f02_04".to_string(),
                value: 7,
            },
            ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY),
        ]
    );
}

#[test]
fn assemble_blocks_non_state_hoisting_across_fade_camera_and_other_actor_moves() {
    let camera_scroll = Stmt::Leaf(LeafStmt::visual_timed(
        "camera_scroll(8, 8, 30)".to_string(),
        30,
    ));
    let face_player = Stmt::Leaf(LeafStmt::player_sync("face_player(\"down\")".to_string()));
    let move_actor = Stmt::Leaf(LeafStmt::actor_move(
        "move_actor(\"obj_01\", 6, 2, 256)".to_string(),
        "obj_01".to_string(),
    ));
    let face_other_actor = Stmt::Leaf(LeafStmt::actor_sync(
        "face_actor(\"obj_02\", \"up\")".to_string(),
        "obj_02".to_string(),
    ));
    let slot1_copy = copy_tiles_stmt(DEFAULT_SLOT1_COPY);

    let pre = vec![
        camera_scroll.clone(),
        face_player.clone(),
        move_actor.clone(),
        face_other_actor.clone(),
    ];
    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(
        Vec::new(),
        pre,
        vec![slot1_copy.clone()],
        Vec::new(),
        &mut audit,
    );

    assert_eq!(audit, TileCopyImportAudit::default());
    assert_eq!(
        assembled,
        vec![
            slot1_copy,
            camera_scroll,
            face_player,
            move_actor,
            face_other_actor,
        ]
    );
    assert!(!contains_non_sync(&assembled[..1]));
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY),
            ScriptOp::CameraScroll {
                tile_x: 8,
                tile_y: 8,
                ticks: 30,
            },
            ScriptOp::FacePlayer {
                facing: "down".to_string(),
            },
            ScriptOp::MoveActor {
                actor_id: "obj_01".to_string(),
                tile_x: 6,
                tile_y: 2,
                speed_subpx: 256,
            },
            ScriptOp::FaceActor {
                actor_id: "obj_02".to_string(),
                facing: "up".to_string(),
            },
        ]
    );
}

#[test]
fn assemble_leaves_all_sync_prelude_untouched_and_merges_hoist_audit() {
    let actor_init = vec![Stmt::Leaf(LeafStmt::actor_sync(
        "face_actor(\"obj_01\", \"up\")".to_string(),
        "obj_01".to_string(),
    ))];
    let pre = vec![
        set_local_stmt(0x04, 1),
        Stmt::Leaf(LeafStmt::music("play_music(\"track_01\")".to_string())),
    ];
    let slot1 = vec![set_local_stmt(0x04, 9), copy_tiles_stmt(DEFAULT_SLOT1_COPY)];
    let mut expected = actor_init.clone();
    expected.extend(pre.clone());
    expected.extend(slot1.clone());

    let mut audit = TileCopyImportAudit::default();
    let assembled =
        assemble_init_handler_audited(vec![actor_init], pre, slot1, Vec::new(), &mut audit);
    assert_eq!(assembled, expected);
    assert_eq!(audit, TileCopyImportAudit::default());
    assert_eq!(
        parse_init_ops(&assembled),
        vec![
            ScriptOp::FaceActor {
                actor_id: "obj_01".to_string(),
                facing: "up".to_string(),
            },
            ScriptOp::SetVar {
                name: "rom_7f02_04".to_string(),
                value: 1,
            },
            ScriptOp::PlayMusic {
                track_id: "track_01".to_string(),
            },
            ScriptOp::SetVar {
                name: "rom_7f02_04".to_string(),
                value: 9,
            },
            ScriptOp::CopyTiles(DEFAULT_SLOT1_COPY),
        ]
    );

    let mut a = TileCopyImportAudit::default();
    a.record_obj00_slot1_hoist_blocked(Slot1HoistBlockReason::PreludeBarrier);
    let mut b = TileCopyImportAudit::default();
    b.record_obj00_slot1_hoist_blocked(Slot1HoistBlockReason::PreludeBarrier);
    b.record_obj00_slot1_hoist_blocked(Slot1HoistBlockReason::DeferredTileCopy);
    a.merge(b);
    assert_eq!(a.obj00_slot1_hoist_blocked, 3);
    assert_eq!(
        a.obj00_slot1_hoist_block_reasons,
        BTreeMap::from([
            (Slot1HoistBlockReason::PreludeBarrier, 2),
            (Slot1HoistBlockReason::DeferredTileCopy, 1),
        ])
    );
}
