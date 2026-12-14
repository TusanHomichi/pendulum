use super::*;

fn contains_yield(stmts: &[Stmt]) -> bool {
    contains_non_sync(stmts)
}

fn assemble_init_handler(
    actor_inits: Vec<Vec<Stmt>>,
    obj0_pre: Vec<Stmt>,
    obj0_slot1: Vec<Stmt>,
    obj0_post: Vec<Stmt>,
) -> Vec<Stmt> {
    let mut audit = TileCopyImportAudit::default();
    assemble_init_handler_audited(actor_inits, obj0_pre, obj0_slot1, obj0_post, &mut audit)
}

fn collect_state_io(stmts: &[Stmt]) -> EffectSummary {
    EffectSummary::of_slice(stmts)
}

fn partition_sync_phase(
    stmts: Vec<Stmt>,
    _slot1_io: &EffectSummary,
    enclosing_cond_reads: &BTreeSet<StateKey>,
) -> (Vec<Stmt>, Vec<Stmt>) {
    let (sync, deferred, _) =
        partition_handler(stmts, &EffectSummary::default(), enclosing_cond_reads);
    (sync, deferred)
}

fn flag_cond(off: u16, bit: u8) -> CondExpr {
    CondExpr::Flag {
        name: format!("rom_7f{off:04x}_b{bit}"),
        key: StateKey::RomGlobalBit(off, bit),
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
    let slot1 = vec![Stmt::Leaf(LeafStmt::copy_tiles(
        "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
    ))];
    let slot1_io = collect_state_io(&slot1);

    // WAR conflict: `set_flag(b0, false)` must NOT hoist ahead of `if flag(b0) { wait(5) }`,
    // while independent `set_flag(b1, true)` CAN hoist into sync before slot1.
    let pre = vec![
        Stmt::If {
            cond: flag_cond(0x0020, 0),
            then_body: vec![Stmt::Leaf(LeafStmt::wait("wait(5)".to_string(), 5))],
            else_body: Vec::new(),
        },
        set_flag_stmt(0x0020, 1, true),
        set_flag_stmt(0x0020, 0, false),
    ];
    let empty = BTreeSet::new();
    let (sync, deferred) = partition_sync_phase(pre, &slot1_io, &empty);
    assert!(!contains_yield(&sync));
    assert_eq!(sync, vec![set_flag_stmt(0x0020, 1, true)]);
    assert_eq!(deferred.len(), 2);

    // Enclosing condition write after a yield stays deferred instead of invalidating the guard.
    let guarded_post_yield = vec![Stmt::If {
        cond: flag_cond(0x0020, 0),
        then_body: vec![
            set_local_stmt(0x04, 1),
            Stmt::Leaf(LeafStmt::wait("wait(5)".to_string(), 5)),
            set_flag_stmt(0x0020, 0, false),
        ],
        else_body: Vec::new(),
    }];
    let (g_sync, g_def) = partition_sync_phase(guarded_post_yield, &slot1_io, &empty);
    assert!(!contains_yield(&g_sync));
    assert_eq!(g_sync.len(), 1);
    assert_eq!(g_def.len(), 1);
    assert!(matches!(
        &g_def[0],
        Stmt::If { then_body, .. } if then_body.len() == 2
    ));

    // Barrier (`say`) prevents hoisting even an unrelated `set_var` after it.
    let barrier_pre = vec![
        Stmt::Leaf(LeafStmt::barrier(
            "say(\"dlg.f80000.000\")".to_string(),
            Vec::new(),
            Vec::new(),
        )),
        set_local_stmt(0x04, 1),
    ];
    let (b_sync, b_def) = partition_sync_phase(barrier_pre, &slot1_io, &empty);
    assert!(b_sync.is_empty());
    assert_eq!(b_def.len(), 2);

    // Maps without any `copy_tiles` in `init` undergo zero reordering.
    let no_copy = vec![
        Stmt::Leaf(LeafStmt::visual_timed("fade_screen(0, 15)".to_string(), 15)),
        set_local_stmt(0x04, 1),
    ];
    let assembled = assemble_init_handler(Vec::new(), no_copy.clone(), Vec::new(), Vec::new());
    assert_eq!(assembled, no_copy);
}

#[test]
fn assemble_places_all_yields_after_slot1_without_breaking_same_actor_facing() {
    let actor_init = vec![Stmt::If {
        cond: flag_cond(0x0020, 0),
        then_body: vec![
            Stmt::Leaf(LeafStmt::actor_move(
                "move_actor(\"obj_01\", 6, 6, 256)".to_string(),
                "obj_01".to_string(),
            )),
            Stmt::Leaf(LeafStmt::actor_sync(
                "face_actor(\"obj_01\", \"left\")".to_string(),
                "obj_01".to_string(),
            )),
        ],
        else_body: vec![Stmt::Leaf(LeafStmt::actor_sync(
            "set_actor_visible(\"obj_01\", false)".to_string(),
            "obj_01".to_string(),
        ))],
    }];
    let slot1 = vec![Stmt::Leaf(LeafStmt::copy_tiles(
        "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
    ))];
    let assembled = assemble_init_handler(vec![actor_init], Vec::new(), slot1, Vec::new());
    let copy_pos = assembled
        .iter()
        .position(|s| matches!(s, Stmt::Leaf(l) if l.domain == EffectDomain::TileCopy))
        .expect("slot1 copy_tiles present");
    assert!(
        !contains_yield(&assembled[..copy_pos]),
        "no yielding op may precede slot1 copy_tiles"
    );
    // `face_actor("obj_01", "left")` stayed paired after `move_actor("obj_01", ...)` in deferred.
    let mut rendered = Vec::new();
    render_stmts(&assembled, 1, &mut rendered);
    let joined = rendered.join("\n");
    let move_idx = joined.find("move_actor(\"obj_01\"").expect("deferred move");
    let face_idx = joined.find("face_actor(\"obj_01\"").expect("deferred face");
    let hide_idx = joined
        .find("set_actor_visible(\"obj_01\", false)")
        .expect("sync hide");
    let copy_idx = joined.find("copy_tiles(").expect("slot1 copy");
    assert!(
        hide_idx < copy_idx && copy_idx < move_idx && move_idx < face_idx,
        "{joined}"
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
        then_body: vec![Stmt::Leaf(LeafStmt::copy_tiles(
            "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
        ))],
        else_body: Vec::new(),
    }];

    let assembled = assemble_init_handler(Vec::new(), pre, slot1, Vec::new());
    let mut rendered = Vec::new();
    render_stmts(&assembled, 1, &mut rendered);
    let joined = rendered.join("\n");
    assert_eq!(
        joined.matches("if flag(\"rom_7f0020_b0\")").count(),
        2,
        "self-mutating conditional must not be split into two guards across slot1:\n{joined}"
    );
}

#[test]
fn assemble_preserves_actor_move_before_pre_actor_face_and_guard_writes() {
    let actor_init = vec![Stmt::If {
        cond: flag_cond(0x0020, 0),
        then_body: vec![Stmt::Leaf(LeafStmt::actor_move(
            "move_actor(\"obj_01\", 6, 2, 256)".to_string(),
            "obj_01".to_string(),
        ))],
        else_body: Vec::new(),
    }];
    let pre = vec![
        set_flag_stmt(0x0020, 0, false),
        Stmt::Leaf(LeafStmt::actor_sync(
            "face_actor(\"obj_01\", \"up\")".to_string(),
            "obj_01".to_string(),
        )),
    ];
    let slot1 = vec![Stmt::Leaf(LeafStmt::copy_tiles(
        "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
    ))];

    let assembled = assemble_init_handler(vec![actor_init], pre, slot1, Vec::new());
    let mut rendered = Vec::new();
    render_stmts(&assembled, 1, &mut rendered);
    let joined = rendered.join("\n");
    let move_idx = joined.find("move_actor(\"obj_01\"").expect("actor move");
    let clear_idx = joined
        .find("set_flag(\"rom_7f0020_b0\", false)")
        .expect("guard clear");
    let face_idx = joined
        .find("face_actor(\"obj_01\", \"up\")")
        .expect("pre face");
    assert!(
        move_idx < clear_idx && move_idx < face_idx,
        "pre_sync must not hoist ahead of conflicting actor_deferred:\n{joined}"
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
        cond: CondExpr::Var {
            name: "rom_7f02_04".to_string(),
            key: StateKey::RomLocal(0x04),
            op: "==",
            value: 1,
        },
        then_body: vec![Stmt::Leaf(LeafStmt::copy_tiles(
            "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
        ))],
        else_body: Vec::new(),
    }];
    let assembled = assemble_init_handler(Vec::new(), barrier_pre, dep_slot1, Vec::new());
    let mut rendered = Vec::new();
    render_stmts(&assembled, 1, &mut rendered);
    let joined = rendered.join("\n");
    let write_idx = joined
        .find("set_var(\"rom_7f02_04\", 1)")
        .expect("prelude write");
    let copy_idx = joined.find("copy_tiles(").expect("slot1 copy");
    assert!(
        write_idx < copy_idx,
        "slot1 must not run before barrier-trapped prelude dependency:\n{joined}"
    );

    // Slot1 local scratch write must not clobber top-level pre_sync -> pre_deferred liveness.
    let liveness_pre = vec![
        set_local_stmt(0x04, 1),
        Stmt::Leaf(LeafStmt::wait("wait(5)".to_string(), 5)),
        Stmt::If {
            cond: CondExpr::Var {
                name: "rom_7f02_04".to_string(),
                key: StateKey::RomLocal(0x04),
                op: "==",
                value: 1,
            },
            then_body: vec![Stmt::Leaf(LeafStmt::sfx(
                "play_sfx(\"sfx_01\")".to_string(),
            ))],
            else_body: Vec::new(),
        },
    ];
    let clobber_slot1 = vec![
        set_local_stmt(0x04, 9),
        Stmt::Leaf(LeafStmt::copy_tiles(
            "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
        )),
    ];
    let assembled = assemble_init_handler(Vec::new(), liveness_pre, clobber_slot1, Vec::new());
    let mut rendered = Vec::new();
    render_stmts(&assembled, 1, &mut rendered);
    let joined = rendered.join("\n");
    let set1_idx = joined
        .find("set_var(\"rom_7f02_04\", 1)")
        .expect("pre_sync write");
    let set9_idx = joined
        .find("set_var(\"rom_7f02_04\", 9)")
        .expect("slot1 scratch write");
    let read_idx = joined
        .find("if var(\"rom_7f02_04\", \"==\", 1)")
        .expect("pre_deferred read");
    assert!(
        !(set1_idx < set9_idx && set9_idx < read_idx),
        "slot1 scratch write must not clobber pre_sync -> pre_deferred local:\n{joined}"
    );
}

#[test]
fn assemble_does_not_hoist_music_or_actor_visibility_across_wait() {
    let pre = vec![
        Stmt::Leaf(LeafStmt::music("play_music(\"track_01\")".to_string())),
        Stmt::Leaf(LeafStmt::actor_sync(
            "set_actor_visible(\"obj_01\", true)".to_string(),
            "obj_01".to_string(),
        )),
        Stmt::Leaf(LeafStmt::wait("wait(60)".to_string(), 60)),
        Stmt::Leaf(LeafStmt::music("stop_music()".to_string())),
        Stmt::Leaf(LeafStmt::actor_sync(
            "set_actor_visible(\"obj_01\", false)".to_string(),
            "obj_01".to_string(),
        )),
    ];
    let slot1 = vec![Stmt::Leaf(LeafStmt::copy_tiles(
        "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
    ))];

    let assembled = assemble_init_handler(Vec::new(), pre, slot1, Vec::new());
    let mut rendered = Vec::new();
    render_stmts(&assembled, 1, &mut rendered);
    let joined = rendered.join("\n");
    let wait_idx = joined.find("wait(60)").expect("wait");
    let stop_idx = joined.find("stop_music()").expect("stop_music");
    let hide_idx = joined
        .find("set_actor_visible(\"obj_01\", false)")
        .expect("hide");
    assert!(
        wait_idx < stop_idx && wait_idx < hide_idx,
        "timed music/visibility changes must not hoist across wait:\n{joined}"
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
        Stmt::Leaf(LeafStmt::copy_tiles(
            "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
        )),
    ];

    let mut expected = actor_init.clone();
    expected.extend(pre.clone());
    let assembled = assemble_init_handler(vec![actor_init], pre, Vec::new(), Vec::new());
    assert_eq!(
        assembled, expected,
        "maps without obj0_slot1 copy_tiles must not be reordered"
    );
}

#[test]
fn assemble_audits_blocked_slot1_hoists_and_preserves_original_order() {
    let slot1_copy = vec![Stmt::Leaf(LeafStmt::copy_tiles(
        "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
    ))];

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
    assert_eq!(audit.obj00_slot1_hoist_blocked, 1);
    assert_eq!(
        audit
            .obj00_slot1_hoist_block_reasons
            .get(&Slot1HoistBlockReason::PreludeBarrier),
        Some(&1)
    );

    // 2. Post-yield copy_tiles in obj0_pre must stay before slot1 copy_tiles.
    let deferred_copy_pre = vec![
        Stmt::Leaf(LeafStmt::wait("wait(10)".to_string(), 10)),
        Stmt::Leaf(LeafStmt::copy_tiles(
            "copy_tiles(0, 0, 1, 1, 6, 6, 11)".to_string(),
        )),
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
    assert_eq!(audit.obj00_slot1_hoist_blocked, 1);
    assert_eq!(
        audit
            .obj00_slot1_hoist_block_reasons
            .get(&Slot1HoistBlockReason::DeferredTileCopy),
        Some(&1)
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
        then_body: vec![Stmt::Leaf(LeafStmt::copy_tiles(
            "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
        ))],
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
    assert_eq!(audit.obj00_slot1_hoist_blocked, 1);
    assert_eq!(
        audit
            .obj00_slot1_hoist_block_reasons
            .get(&Slot1HoistBlockReason::PreludeWriteReadBySlot1),
        Some(&1)
    );

    // 4. Slot1 scratch-local write conflicting with default-0 deferred read fails closed.
    let default_zero_actor = vec![Stmt::If {
        cond: CondExpr::Var {
            name: "rom_7f02_04".to_string(),
            key: StateKey::RomLocal(0x04),
            op: "==",
            value: 0,
        },
        then_body: vec![Stmt::Leaf(LeafStmt::actor_move(
            "move_actor(\"obj_01\", 6, 2, 256)".to_string(),
            "obj_01".to_string(),
        ))],
        else_body: Vec::new(),
    }];
    let clobber_slot1 = vec![
        set_local_stmt(0x04, 7),
        Stmt::Leaf(LeafStmt::copy_tiles(
            "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
        )),
    ];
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
    assert_eq!(audit.obj00_slot1_hoist_blocked, 1);
    assert_eq!(
        audit
            .obj00_slot1_hoist_block_reasons
            .get(&Slot1HoistBlockReason::Slot1WriteConflictsWithDeferred),
        Some(&1)
    );
}

#[test]
fn assemble_blocks_non_state_hoisting_across_fade_camera_and_other_actor_moves() {
    let pre = vec![
        Stmt::Leaf(LeafStmt::visual_timed(
            "camera_scroll(8, 8, 30)".to_string(),
            30,
        )),
        Stmt::Leaf(LeafStmt::player_sync("face_player(\"down\")".to_string())),
        Stmt::Leaf(LeafStmt::actor_move(
            "move_actor(\"obj_01\", 6, 2, 256)".to_string(),
            "obj_01".to_string(),
        )),
        Stmt::Leaf(LeafStmt::actor_sync(
            "face_actor(\"obj_02\", \"up\")".to_string(),
            "obj_02".to_string(),
        )),
    ];
    let slot1 = vec![Stmt::Leaf(LeafStmt::copy_tiles(
        "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
    ))];

    let mut audit = TileCopyImportAudit::default();
    let assembled = assemble_init_handler_audited(Vec::new(), pre, slot1, Vec::new(), &mut audit);
    assert_eq!(audit.obj00_slot1_hoist_blocked, 0);
    let mut rendered = Vec::new();
    render_stmts(&assembled, 1, &mut rendered);
    let joined = rendered.join("\n");
    let copy_idx = joined.find("copy_tiles(").expect("slot1 copy");
    let cam_idx = joined.find("camera_scroll(").expect("camera scroll");
    let face_player_idx = joined.find("face_player(").expect("face player");
    let move_idx = joined.find("move_actor(\"obj_01\"").expect("actor move");
    let face_other_idx = joined
        .find("face_actor(\"obj_02\"")
        .expect("other actor face");
    assert!(
        copy_idx < cam_idx
            && cam_idx < face_player_idx
            && face_player_idx < move_idx
            && move_idx < face_other_idx,
        "non-state ops must not hoist past camera/actor yields:\n{joined}"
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
    let slot1 = vec![
        set_local_stmt(0x04, 9),
        Stmt::Leaf(LeafStmt::copy_tiles(
            "copy_tiles(2, 2, 1, 1, 6, 6, 11)".to_string(),
        )),
    ];
    let mut expected = actor_init.clone();
    expected.extend(pre.clone());
    expected.extend(slot1.clone());

    let mut audit = TileCopyImportAudit::default();
    let assembled =
        assemble_init_handler_audited(vec![actor_init], pre, slot1, Vec::new(), &mut audit);
    assert_eq!(assembled, expected);
    assert_eq!(audit.obj00_slot1_hoist_blocked, 0);
    assert!(audit.obj00_slot1_hoist_block_reasons.is_empty());

    let mut a = TileCopyImportAudit::default();
    a.record_obj00_slot1_hoist_blocked(Slot1HoistBlockReason::PreludeBarrier);
    let mut b = TileCopyImportAudit::default();
    b.record_obj00_slot1_hoist_blocked(Slot1HoistBlockReason::PreludeBarrier);
    b.record_obj00_slot1_hoist_blocked(Slot1HoistBlockReason::DeferredTileCopy);
    a.merge(b);
    assert_eq!(a.obj00_slot1_hoist_blocked, 3);
    assert_eq!(
        a.obj00_slot1_hoist_block_reasons
            .get(&Slot1HoistBlockReason::PreludeBarrier),
        Some(&2)
    );
    assert_eq!(
        a.obj00_slot1_hoist_block_reasons
            .get(&Slot1HoistBlockReason::DeferredTileCopy),
        Some(&1)
    );
}
