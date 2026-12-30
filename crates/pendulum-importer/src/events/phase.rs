use std::collections::BTreeSet;

use crate::tile_copy::{Slot1HoistBlockReason, TileCopyImportAudit};

/// Typed state location read by script conditions or written by script mutations.
///
/// Mirrors `WorldSim`'s synchronized `$7F:0000..$7F:01FF` byte/bit model and
/// `$7F:0200..$7F:02FF` scratch local RAM so phase partitioning never inspects
/// rendered `.script` text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum StateKey {
    /// Single bit (`0..8`) of a persistent bank `$7F` byte (`rom_7fXXXX_bN`).
    RomGlobalBit(u16, u8),
    /// Whole persistent bank `$7F` byte (`rom_7fXXXX`), aliasing all 8 bits of that byte.
    RomGlobalByte(u16),
    /// Scratch local event RAM slot (`$7F:0200` indexed by script byte `local_idx`).
    RomLocal(u8),
    /// Inventory count for raw item ID `item_NNN`.
    Item(u8),
    /// Party composition (`add_party` / `remove_party` / `set_party_leader` / `in_party`).
    Party,
    /// Gold counter (`give_gold` / `take_gold` / `open_shop`).
    Gold,
}

impl StateKey {
    /// Returns whether `self` and `other` can alias the same runtime state cell.
    pub(crate) const fn conflicts_with(self, other: Self) -> bool {
        match (self, other) {
            (Self::RomGlobalBit(a, ba), Self::RomGlobalBit(b, bb)) => a == b && ba == bb,
            (Self::RomGlobalBit(a, _), Self::RomGlobalByte(b))
            | (Self::RomGlobalByte(a), Self::RomGlobalBit(b, _))
            | (Self::RomGlobalByte(a), Self::RomGlobalByte(b)) => a == b,
            (Self::RomLocal(a), Self::RomLocal(b)) => a == b,
            (Self::Item(a), Self::Item(b)) => a == b,
            (Self::Party, Self::Party) | (Self::Gold, Self::Gold) => true,
            _ => false,
        }
    }
}

/// Typed conditional predicate decoded from ROM event branch opcodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CondExpr {
    Flag {
        name: String,
        key: StateKey,
    },
    Var {
        name: String,
        key: StateKey,
        op: &'static str,
        value: u16,
    },
    VarCmp {
        lhs_name: String,
        lhs_key: StateKey,
        op: &'static str,
        rhs_name: String,
        rhs_key: StateKey,
    },
    HasItem {
        item_id: String,
        raw_id: u8,
    },
    InParty {
        char_id: String,
    },
    HasGold {
        amount: u16,
    },
    ActorActive {
        actor_id: String,
    },
    ActorNear {
        actor_id: String,
    },
    InputHeld {
        button: &'static str,
    },
    InputPressed {
        button: &'static str,
    },
    Not(Box<CondExpr>),
}

impl CondExpr {
    /// Negates this predicate without string prefix manipulation.
    pub(crate) fn invert(self) -> Self {
        match self {
            Self::Not(inner) => *inner,
            other => Self::Not(Box::new(other)),
        }
    }

    /// Formats this predicate in Pendulum `.script` syntax.
    pub(crate) fn render(&self) -> String {
        match self {
            Self::Flag { name, .. } => format!("flag(\"{name}\")"),
            Self::Var {
                name, op, value, ..
            } => format!("var(\"{name}\", \"{op}\", {value})"),
            Self::VarCmp {
                lhs_name,
                op,
                rhs_name,
                ..
            } => format!("var_cmp(\"{lhs_name}\", \"{op}\", \"{rhs_name}\")"),
            Self::HasItem { item_id, .. } => format!("has_item(\"{item_id}\")"),
            Self::InParty { char_id } => format!("in_party(\"{char_id}\")"),
            Self::HasGold { amount } => format!("has_gold({amount})"),
            Self::ActorActive { actor_id } => format!("actor_active(\"{actor_id}\")"),
            Self::ActorNear { actor_id } => format!("actor_near(\"{actor_id}\")"),
            Self::InputHeld { button } => format!("input_held(\"{button}\")"),
            Self::InputPressed { button } => format!("input_pressed(\"{button}\")"),
            Self::Not(inner) => format!("not {}", inner.render()),
        }
    }

    /// Appends every `StateKey` read when evaluating this condition.
    pub(crate) fn collect_reads(&self, out: &mut BTreeSet<StateKey>) {
        match self {
            Self::Flag { key, .. } | Self::Var { key, .. } => {
                out.insert(*key);
            }
            Self::VarCmp {
                lhs_key, rhs_key, ..
            } => {
                out.insert(*lhs_key);
                out.insert(*rhs_key);
            }
            Self::HasItem { raw_id, .. } => {
                out.insert(StateKey::Item(*raw_id));
            }
            Self::InParty { .. } => {
                out.insert(StateKey::Party);
            }
            Self::HasGold { .. } => {
                out.insert(StateKey::Gold);
            }
            Self::ActorActive { .. }
            | Self::ActorNear { .. }
            | Self::InputHeld { .. }
            | Self::InputPressed { .. } => {}
            Self::Not(inner) => inner.collect_reads(out),
        }
    }

    /// Appends any single-bit `flag(...)` referenced by this condition.
    pub(crate) fn collect_referenced_flags(&self, out: &mut BTreeSet<String>) {
        match self {
            Self::Flag { name, .. } => {
                out.insert(name.clone());
            }
            Self::Not(inner) => inner.collect_referenced_flags(out),
            Self::Var { .. }
            | Self::VarCmp { .. }
            | Self::HasItem { .. }
            | Self::InParty { .. }
            | Self::HasGold { .. }
            | Self::ActorActive { .. }
            | Self::ActorNear { .. }
            | Self::InputHeld { .. }
            | Self::InputPressed { .. } => {}
        }
    }
}

/// Runtime drain behavior of a leaf statement in `WorldSim::drain_script_queue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExecPhase {
    /// Completes synchronously without yielding or interrupting map-entry drain.
    Sync,
    /// Yields `drain_script_queue` for animation, movement, or timing (`wait`,
    /// `fade_screen` with `ticks > 0`, `move_actor`, `move_player`, `camera_scroll`,
    /// `camera_reset`, `portal_effect` with `ticks > 0`).
    Yields,
    /// Interactive or control-flow barrier (`say`, `choice`, `open_shop`,
    /// `start_battle`, `start_field_battle`, `warp`): yields or interrupts and
    /// prevents hoisting any subsequent statements or `obj_00` slot 1 across it.
    Barrier,
}

/// Non-state observable effect domain used to preserve ordering across yields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EffectDomain {
    /// Pure progression/scratch state mutation (vars, flags, items, gold, party, heal).
    State,
    /// Synchronous tile-plane mutation (`copy_tiles`).
    TileCopy,
    /// Actor-local visibility, facing, or movement targeting one actor ID.
    Actor(String),
    /// Player facing or movement.
    Player,
    /// Background music state (`play_music`, `stop_music`).
    Music,
    /// One-shot timed sound cue (`play_sfx`).
    Sfx,
    /// Screen/camera visual effect (`fade_screen`, `screen_shake`, `camera_*`, `portal_effect`).
    Visual,
    /// Timing or interactive control flow (`wait`, `say`, `open_shop`, `start_*battle`, `warp`).
    Timeline,
}

/// One typed leaf `.script` command with execution phase and dependence metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeafStmt {
    pub(crate) line: String,
    pub(crate) phase: ExecPhase,
    pub(crate) domain: EffectDomain,
    pub(crate) reads: Vec<StateKey>,
    pub(crate) writes: Vec<StateKey>,
    pub(crate) referenced_flag: Option<String>,
}

impl LeafStmt {
    fn new(line: String, phase: ExecPhase, domain: EffectDomain) -> Self {
        Self {
            line,
            phase,
            domain,
            reads: Vec::new(),
            writes: Vec::new(),
            referenced_flag: None,
        }
    }

    pub(crate) fn sync_state(
        line: String,
        reads: Vec<StateKey>,
        writes: Vec<StateKey>,
        referenced_flag: Option<String>,
    ) -> Self {
        Self {
            line,
            phase: ExecPhase::Sync,
            domain: EffectDomain::State,
            reads,
            writes,
            referenced_flag,
        }
    }

    pub(crate) fn copy_tiles(line: String) -> Self {
        Self::new(line, ExecPhase::Sync, EffectDomain::TileCopy)
    }

    pub(crate) fn actor_sync(line: String, actor_id: String) -> Self {
        Self::new(line, ExecPhase::Sync, EffectDomain::Actor(actor_id))
    }

    pub(crate) fn actor_move(line: String, actor_id: String) -> Self {
        Self::new(line, ExecPhase::Yields, EffectDomain::Actor(actor_id))
    }

    pub(crate) fn player_sync(line: String) -> Self {
        Self::new(line, ExecPhase::Sync, EffectDomain::Player)
    }

    pub(crate) fn player_move(line: String) -> Self {
        Self::new(line, ExecPhase::Yields, EffectDomain::Player)
    }

    pub(crate) fn music(line: String) -> Self {
        Self::new(line, ExecPhase::Sync, EffectDomain::Music)
    }

    pub(crate) fn sfx(line: String) -> Self {
        Self::new(line, ExecPhase::Sync, EffectDomain::Sfx)
    }

    pub(crate) fn visual_timed(line: String, ticks: u16) -> Self {
        let phase = if ticks > 0 {
            ExecPhase::Yields
        } else {
            ExecPhase::Sync
        };
        Self::new(line, phase, EffectDomain::Visual)
    }

    pub(crate) fn screen_shake(line: String) -> Self {
        Self::new(line, ExecPhase::Sync, EffectDomain::Visual)
    }

    pub(crate) fn wait(line: String, ticks: u16) -> Self {
        let phase = if ticks > 0 {
            ExecPhase::Yields
        } else {
            ExecPhase::Sync
        };
        Self::new(line, phase, EffectDomain::Timeline)
    }

    pub(crate) fn barrier(line: String, reads: Vec<StateKey>, writes: Vec<StateKey>) -> Self {
        Self {
            line,
            phase: ExecPhase::Barrier,
            domain: EffectDomain::Timeline,
            reads,
            writes,
            referenced_flag: None,
        }
    }
}

/// Typed structured statement tree emitted by event decompilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Stmt {
    Leaf(LeafStmt),
    If {
        cond: CondExpr,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
    Choice {
        dialogue_id: String,
        options: Vec<(String, Vec<Stmt>)>,
    },
}

/// Pushes a structured `if` / `else` statement, pruning empty branches and inverting
/// `cond` when only the `else` branch is non-empty.
pub(crate) fn push_conditional_stmt(
    out: &mut Vec<Stmt>,
    cond: CondExpr,
    then_body: Vec<Stmt>,
    else_body: Vec<Stmt>,
) {
    match (then_body.is_empty(), else_body.is_empty()) {
        (false, false) => out.push(Stmt::If {
            cond,
            then_body,
            else_body,
        }),
        (false, true) => out.push(Stmt::If {
            cond,
            then_body,
            else_body: Vec::new(),
        }),
        (true, false) => out.push(Stmt::If {
            cond: cond.invert(),
            then_body: else_body,
            else_body: Vec::new(),
        }),
        (true, true) => {}
    }
}

/// Returns `true` when any path through `stmts` reads `StateKey::RomLocal(slot)`
/// before that slot is unconditionally written.
pub(crate) fn reads_local_before_write(stmts: &[Stmt], slot: u8) -> bool {
    let target = StateKey::RomLocal(slot);
    for stmt in stmts {
        match stmt {
            Stmt::Leaf(leaf) => {
                if leaf.reads.contains(&target) {
                    return true;
                }
                if leaf.writes.contains(&target) {
                    return false;
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let mut cond_reads = BTreeSet::new();
                cond.collect_reads(&mut cond_reads);
                if cond_reads.contains(&target) {
                    return true;
                }
                if reads_local_before_write(then_body, slot)
                    || reads_local_before_write(else_body, slot)
                {
                    return true;
                }
                if !else_body.is_empty()
                    && must_write_local(then_body, slot)
                    && must_write_local(else_body, slot)
                {
                    return false;
                }
            }
            Stmt::Choice { options, .. } => {
                if options
                    .iter()
                    .any(|(_, body)| reads_local_before_write(body, slot))
                {
                    return true;
                }
                if !options.is_empty()
                    && options.iter().all(|(_, body)| must_write_local(body, slot))
                {
                    return false;
                }
            }
        }
    }
    false
}

fn must_write_local(stmts: &[Stmt], slot: u8) -> bool {
    let target = StateKey::RomLocal(slot);
    stmts.iter().any(|stmt| match stmt {
        Stmt::Leaf(leaf) => leaf.writes.contains(&target),
        Stmt::If {
            then_body,
            else_body,
            ..
        } => {
            !else_body.is_empty()
                && must_write_local(then_body, slot)
                && must_write_local(else_body, slot)
        }
        Stmt::Choice { options, .. } => {
            !options.is_empty() && options.iter().all(|(_, body)| must_write_local(body, slot))
        }
    })
}

/// Returns `true` when any emitted statement in `stmts` is a `copy_tiles` op.
pub(crate) fn contains_copy_tiles(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Leaf(leaf) => leaf.domain == EffectDomain::TileCopy,
        Stmt::If {
            then_body,
            else_body,
            ..
        } => contains_copy_tiles(then_body) || contains_copy_tiles(else_body),
        Stmt::Choice { options, .. } => options.iter().any(|(_, body)| contains_copy_tiles(body)),
    })
}

fn contains_non_sync(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Leaf(leaf) => leaf.phase != ExecPhase::Sync,
        Stmt::If {
            then_body,
            else_body,
            ..
        } => contains_non_sync(then_body) || contains_non_sync(else_body),
        Stmt::Choice { .. } => true,
    })
}

/// Collects every `flag(...)` / `set_flag(...)` name from actually emitted statements.
pub(crate) fn collect_referenced_flags(stmts: &[Stmt], out: &mut BTreeSet<String>) {
    for stmt in stmts {
        match stmt {
            Stmt::Leaf(leaf) => {
                if let Some(flag) = &leaf.referenced_flag {
                    out.insert(flag.clone());
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                cond.collect_referenced_flags(out);
                collect_referenced_flags(then_body, out);
                collect_referenced_flags(else_body, out);
            }
            Stmt::Choice { options, .. } => {
                for (_, body) in options {
                    collect_referenced_flags(body, out);
                }
            }
        }
    }
}

/// Renders structured statements into indented Pendulum `.script` source lines.
pub(crate) fn render_stmts(stmts: &[Stmt], indent_depth: usize, out: &mut Vec<String>) {
    let indent = "  ".repeat(indent_depth);
    for stmt in stmts {
        match stmt {
            Stmt::Leaf(leaf) => out.push(format!("{indent}{}", leaf.line)),
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                out.push(format!("{indent}if {} {{", cond.render()));
                render_stmts(then_body, indent_depth + 1, out);
                if !else_body.is_empty() {
                    out.push(format!("{indent}}} else {{"));
                    render_stmts(else_body, indent_depth + 1, out);
                }
                out.push(format!("{indent}}}"));
            }
            Stmt::Choice {
                dialogue_id,
                options,
            } => {
                let inner_indent = "  ".repeat(indent_depth + 1);
                out.push(format!("{indent}choice(\"{dialogue_id}\") {{"));
                for (label, body) in options {
                    out.push(format!("{inner_indent}option(\"{label}\") {{"));
                    render_stmts(body, indent_depth + 2, out);
                    out.push(format!("{inner_indent}}}"));
                }
                out.push(format!("{indent}}}"));
            }
        }
    }
}

fn concat_original(
    actor_inits: Vec<Vec<Stmt>>,
    obj0_pre: Vec<Stmt>,
    obj0_slot1: Vec<Stmt>,
    obj0_post: Vec<Stmt>,
) -> Vec<Stmt> {
    let mut out = Vec::new();
    for stmts in actor_inits {
        out.extend(stmts);
    }
    out.extend(obj0_pre);
    out.extend(obj0_slot1);
    out.extend(obj0_post);
    out
}

/// Assembles `handler init("<map_id>")` statements while preserving retail hook order.
///
/// Only activates when `obj_00` slot 1 (`$C0:595C`) emits `copy_tiles` behind a
/// yielding or barrier prelude; maps without a synchronous slot-1 hook (or whose
/// prelude is already synchronous) keep their exact original order untouched.
/// If cross-handler, barrier, or state-liveness dependencies prevent hoisting
/// `obj_00` slot 1 safely, falls back to the original order and records the reason
/// in `audit`.
pub(crate) fn assemble_init_handler_audited(
    actor_inits: Vec<Vec<Stmt>>,
    obj0_pre: Vec<Stmt>,
    obj0_slot1: Vec<Stmt>,
    obj0_post: Vec<Stmt>,
    audit: &mut TileCopyImportAudit,
) -> Vec<Stmt> {
    let slot1_fx = EffectSummary::of_slice(&obj0_slot1);
    if !slot1_fx.has_tile_copy {
        return concat_original(actor_inits, obj0_pre, obj0_slot1, obj0_post);
    }
    let has_prelude_yield =
        actor_inits.iter().any(|stmts| contains_non_sync(stmts)) || contains_non_sync(&obj0_pre);
    if !has_prelude_yield {
        return concat_original(actor_inits, obj0_pre, obj0_slot1, obj0_post);
    }

    let orig_actor_inits = actor_inits.clone();
    let orig_obj0_pre = obj0_pre.clone();
    let no_enclosing = BTreeSet::new();

    let mut all_sync = Vec::new();
    let mut all_deferred = Vec::new();
    let mut all_def_fx = EffectSummary::default();

    for stmts in actor_inits {
        let (sync_part, def_part, local_def_fx) =
            partition_handler(stmts, &all_def_fx, &no_enclosing);
        all_sync.extend(sync_part);
        all_deferred.extend(def_part);
        all_def_fx.merge(&local_def_fx);
    }

    let (pre_sync, pre_deferred, pre_def_fx) =
        partition_handler(obj0_pre, &all_def_fx, &no_enclosing);
    all_sync.extend(pre_sync);
    all_deferred.extend(pre_deferred);
    all_def_fx.merge(&pre_def_fx);

    if let Some(reason) = slot1_hoist_block_reason(&slot1_fx, &all_def_fx) {
        audit.record_obj00_slot1_hoist_blocked(reason);
        return concat_original(orig_actor_inits, orig_obj0_pre, obj0_slot1, obj0_post);
    }

    let mut out = Vec::new();
    out.extend(all_sync);
    out.extend(obj0_slot1);
    out.extend(all_deferred);
    out.extend(obj0_post);
    out
}

#[derive(Default)]
struct EffectSummary {
    has_any: bool,
    has_non_sync: bool,
    has_barrier: bool,
    has_timeline_or_visual: bool,
    has_timed_presentation: bool,
    has_non_state: bool,
    has_tile_copy: bool,
    has_player: bool,
    has_music: bool,
    actors: BTreeSet<String>,
    reads: BTreeSet<StateKey>,
    writes: BTreeSet<StateKey>,
}

impl EffectSummary {
    fn of_stmt(stmt: &Stmt) -> Self {
        let mut summary = Self::default();
        summary.record_stmt(stmt);
        summary
    }

    fn of_slice(stmts: &[Stmt]) -> Self {
        let mut summary = Self::default();
        for stmt in stmts {
            summary.record_stmt(stmt);
        }
        summary
    }

    fn record_stmt(&mut self, stmt: &Stmt) {
        self.has_any = true;
        match stmt {
            Stmt::Leaf(leaf) => {
                if leaf.phase != ExecPhase::Sync {
                    self.has_non_sync = true;
                }
                if leaf.phase == ExecPhase::Barrier {
                    self.has_barrier = true;
                }
                self.reads.extend(leaf.reads.iter().copied());
                self.writes.extend(leaf.writes.iter().copied());
                match &leaf.domain {
                    EffectDomain::State => {}
                    EffectDomain::TileCopy => {
                        self.has_non_state = true;
                        self.has_tile_copy = true;
                    }
                    EffectDomain::Actor(id) => {
                        self.has_non_state = true;
                        self.actors.insert(id.clone());
                    }
                    EffectDomain::Player => {
                        self.has_non_state = true;
                        self.has_player = true;
                    }
                    EffectDomain::Music => {
                        self.has_non_state = true;
                        self.has_music = true;
                    }
                    EffectDomain::Sfx => {
                        self.has_non_state = true;
                        self.has_timed_presentation = true;
                    }
                    EffectDomain::Visual | EffectDomain::Timeline => {
                        self.has_non_state = true;
                        self.has_timed_presentation = true;
                        self.has_timeline_or_visual = true;
                    }
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                cond.collect_reads(&mut self.reads);
                for s in then_body {
                    self.record_stmt(s);
                }
                for s in else_body {
                    self.record_stmt(s);
                }
            }
            Stmt::Choice { options, .. } => {
                self.has_non_sync = true;
                self.has_barrier = true;
                self.has_non_state = true;
                self.has_timed_presentation = true;
                self.has_timeline_or_visual = true;
                for (_, body) in options {
                    for s in body {
                        self.record_stmt(s);
                    }
                }
            }
        }
    }

    fn merge(&mut self, other: &Self) {
        self.has_any |= other.has_any;
        self.has_non_sync |= other.has_non_sync;
        self.has_barrier |= other.has_barrier;
        self.has_timeline_or_visual |= other.has_timeline_or_visual;
        self.has_timed_presentation |= other.has_timed_presentation;
        self.has_non_state |= other.has_non_state;
        self.has_tile_copy |= other.has_tile_copy;
        self.has_player |= other.has_player;
        self.has_music |= other.has_music;
        self.actors.extend(other.actors.iter().cloned());
        self.reads.extend(other.reads.iter().copied());
        self.writes.extend(other.writes.iter().copied());
    }
}

fn keys_conflict(a: &BTreeSet<StateKey>, b: &BTreeSet<StateKey>) -> bool {
    a.iter().any(|ka| b.iter().any(|kb| ka.conflicts_with(*kb)))
}

fn state_conflicts(a: &EffectSummary, b: &EffectSummary) -> bool {
    keys_conflict(&a.reads, &b.writes)
        || keys_conflict(&a.writes, &b.reads)
        || keys_conflict(&a.writes, &b.writes)
}

fn can_hoist_past(
    candidate: &EffectSummary,
    local_def: &EffectSummary,
    prior_def: &EffectSummary,
    enclosing_cond_reads: &BTreeSet<StateKey>,
) -> bool {
    if !local_def.has_any && !prior_def.has_any {
        return true;
    }
    if local_def.has_barrier || prior_def.has_barrier || candidate.has_timed_presentation {
        return false;
    }
    if keys_conflict(&candidate.writes, enclosing_cond_reads) {
        return false;
    }
    // Never hoist any observable non-state effect (music, actor visibility/facing,
    // player facing, tile_copy, sfx, visual) across a yield within the same handler.
    if local_def.has_any && candidate.has_non_state {
        return false;
    }
    if prior_def.has_any {
        if prior_def.has_timeline_or_visual && candidate.has_non_state {
            return false;
        }
        if (candidate.has_tile_copy && prior_def.has_tile_copy)
            || (candidate.has_music && prior_def.has_music)
            || (candidate.has_player && prior_def.has_player)
            || candidate
                .actors
                .iter()
                .any(|a| prior_def.actors.contains(a))
            || state_conflicts(candidate, prior_def)
        {
            return false;
        }
    }
    !local_def.has_any || !state_conflicts(candidate, local_def)
}

fn slot1_hoist_block_reason(
    slot1_fx: &EffectSummary,
    deferred: &EffectSummary,
) -> Option<Slot1HoistBlockReason> {
    if slot1_fx.has_non_sync {
        return Some(Slot1HoistBlockReason::Slot1NonSync);
    }
    if deferred.has_barrier {
        return Some(Slot1HoistBlockReason::PreludeBarrier);
    }
    if deferred.has_tile_copy {
        return Some(Slot1HoistBlockReason::DeferredTileCopy);
    }
    if keys_conflict(&deferred.writes, &slot1_fx.reads) {
        return Some(Slot1HoistBlockReason::PreludeWriteReadBySlot1);
    }
    if keys_conflict(&deferred.reads, &slot1_fx.writes)
        || keys_conflict(&deferred.writes, &slot1_fx.writes)
    {
        return Some(Slot1HoistBlockReason::Slot1WriteConflictsWithDeferred);
    }
    if (slot1_fx.has_music && deferred.has_music)
        || (slot1_fx.has_player && deferred.has_player)
        || slot1_fx.actors.iter().any(|a| deferred.actors.contains(a))
        || (slot1_fx.has_timed_presentation && deferred.has_any)
    {
        return Some(Slot1HoistBlockReason::Slot1NonSync);
    }
    None
}

/// Splits one handler's `stmts` into `(sync_before_slot1, deferred_after_slot1, local_def_fx)`.
///
/// Structural invariants:
/// - `sync_before_slot1` never contains any `Yields`, `Barrier`, or `Choice` statement.
/// - No `Stmt::If` is ever split if its sync prefix mutates its own (or any enclosing) guard.
/// - No statement hoists past a barrier, or past conflicting earlier-handler deferred effects.
/// - Within a handler, no observable non-state effect hoists past an earlier yield.
fn partition_handler(
    stmts: Vec<Stmt>,
    prior_def: &EffectSummary,
    enclosing_cond_reads: &BTreeSet<StateKey>,
) -> (Vec<Stmt>, Vec<Stmt>, EffectSummary) {
    let mut sync = Vec::new();
    let mut deferred = Vec::new();
    let mut local_def = EffectSummary::default();

    for stmt in stmts {
        if local_def.has_barrier || prior_def.has_barrier {
            local_def.record_stmt(&stmt);
            deferred.push(stmt);
            continue;
        }
        match stmt {
            Stmt::Leaf(leaf) if leaf.phase == ExecPhase::Sync => {
                let stmt = Stmt::Leaf(leaf);
                let candidate = EffectSummary::of_stmt(&stmt);
                if can_hoist_past(&candidate, &local_def, prior_def, enclosing_cond_reads) {
                    sync.push(stmt);
                } else {
                    local_def.record_stmt(&stmt);
                    deferred.push(stmt);
                }
            }
            Stmt::Leaf(_) | Stmt::Choice { .. } => {
                local_def.record_stmt(&stmt);
                deferred.push(stmt);
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let mut inner_enclosing = enclosing_cond_reads.clone();
                cond.collect_reads(&mut inner_enclosing);

                let (then_sync, then_def, _) =
                    partition_handler(then_body.clone(), prior_def, &inner_enclosing);
                let (else_sync, else_def, _) =
                    partition_handler(else_body.clone(), prior_def, &inner_enclosing);

                if then_def.is_empty() && else_def.is_empty() {
                    let mut whole = Vec::new();
                    push_conditional_stmt(&mut whole, cond, then_sync, else_sync);
                    for s in whole {
                        let candidate = EffectSummary::of_stmt(&s);
                        if can_hoist_past(&candidate, &local_def, prior_def, enclosing_cond_reads) {
                            sync.push(s);
                        } else {
                            local_def.record_stmt(&s);
                            deferred.push(s);
                        }
                    }
                    continue;
                }

                let mut sync_part = Vec::new();
                push_conditional_stmt(&mut sync_part, cond.clone(), then_sync, else_sync);
                let sync_fx = EffectSummary::of_slice(&sync_part);

                // Never split a conditional whose sync prefix mutates its own or any enclosing guard.
                let mutates_guard = keys_conflict(&sync_fx.writes, &inner_enclosing);
                let can_split = !sync_part.is_empty()
                    && !mutates_guard
                    && can_hoist_past(&sync_fx, &local_def, prior_def, enclosing_cond_reads);

                if can_split {
                    let mut def_part = Vec::new();
                    push_conditional_stmt(&mut def_part, cond, then_def, else_def);
                    sync.extend(sync_part);
                    for s in def_part {
                        local_def.record_stmt(&s);
                        deferred.push(s);
                    }
                } else {
                    let mut whole = Vec::new();
                    push_conditional_stmt(&mut whole, cond, then_body, else_body);
                    for s in whole {
                        local_def.record_stmt(&s);
                        deferred.push(s);
                    }
                }
            }
        }
    }

    (sync, deferred, local_def)
}

#[cfg(test)]
mod tests;
