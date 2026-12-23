use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use pendulum_schema::{
    CharacterDef, DialogueEntry, EndingDef, EnemyDef, EraDef, ItemDef, MapDef, MinigameDef, ShopDef,
};

use crate::diagnostics::{Diagnostic, suggest_closest};
use crate::script::{
    ScriptCondition, ScriptHandlerKind, ScriptOp, ScriptSpan, SpannedHandlerTarget, SpannedOpKind,
    SpannedScriptOp,
};
use crate::sim::{AppliedTileCopy, validate_tile_copy_op_for_map};
use crate::vfs::ContentError;
use crate::vfs_validate::battle_reference_errors;

use super::LoadedTable;

pub(super) struct ScriptFileAst<'a> {
    pub(super) id: &'a str,
    pub(super) path: &'a Path,
    pub(super) raw_lines: Vec<&'a str>,
    pub(super) handler_targets: &'a [SpannedHandlerTarget],
    pub(super) handlers: &'a BTreeMap<(ScriptHandlerKind, String), Vec<SpannedScriptOp>>,
}

pub(super) struct ValidationDb<'a> {
    pub(super) dialogue: &'a LoadedTable<'a, DialogueEntry>,
    pub(super) items: &'a LoadedTable<'a, ItemDef>,
    pub(super) characters: &'a LoadedTable<'a, CharacterDef>,
    pub(super) enemies: &'a LoadedTable<'a, EnemyDef>,
    pub(super) shops: &'a LoadedTable<'a, ShopDef>,
    pub(super) eras: &'a LoadedTable<'a, EraDef>,
    pub(super) minigames: &'a LoadedTable<'a, MinigameDef>,
    pub(super) endings: &'a LoadedTable<'a, EndingDef>,
    pub(super) maps: &'a LoadedTable<'a, MapDef>,
    pub(super) known_flags: &'a BTreeSet<String>,
    pub(super) sprites_ok: bool,
    pub(super) known_sprites: &'a BTreeSet<String>,
}

pub(super) fn collect_set_flags_from_ops(ops: &[SpannedScriptOp], out: &mut BTreeSet<String>) {
    for op in ops {
        match &op.kind {
            SpannedOpKind::Leaf(ScriptOp::SetFlag { flag, .. }) => {
                out.insert(flag.clone());
            }
            SpannedOpKind::Leaf(
                ScriptOp::StartFieldBattle {
                    removed_slots: Some(name),
                    ..
                }
                | ScriptOp::SetVar { name, .. }
                | ScriptOp::AddVar { name, .. }
                | ScriptOp::SubVar { name, .. }
                | ScriptOp::CopyVar { dst: name, .. }
                | ScriptOp::SetBits { name, .. }
                | ScriptOp::ClearBits { name, .. }
                | ScriptOp::AddVarVar { dst: name, .. }
                | ScriptOp::SubVarVar { dst: name, .. }
                | ScriptOp::AndVar { name, .. }
                | ScriptOp::XorVar { name, .. }
                | ScriptOp::ShrVar { name, .. }
                | ScriptOp::RandomVar { name }
                | ScriptOp::CountItem { dst_var: name, .. }
                | ScriptOp::GetActorFacing { dst: name, .. }
                | ScriptOp::GetPlayerFacing { dst: name },
            ) => {
                insert_rom_byte_flag_bits(name, out);
            }
            SpannedOpKind::Leaf(
                ScriptOp::GetActorPos { dst_x, dst_y, .. }
                | ScriptOp::GetPlayerPos { dst_x, dst_y },
            ) => {
                insert_rom_byte_flag_bits(dst_x, out);
                insert_rom_byte_flag_bits(dst_y, out);
            }
            SpannedOpKind::Leaf(_) => {}
            SpannedOpKind::If {
                then_ops, else_ops, ..
            } => {
                collect_set_flags_from_ops(then_ops, out);
                collect_set_flags_from_ops(else_ops, out);
            }
            SpannedOpKind::Choice { options, .. } => {
                for (_, branch) in options {
                    collect_set_flags_from_ops(branch, out);
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct BoundScriptContext {
    pub(super) maps: BTreeSet<String>,
    pub(super) actors: BTreeSet<String>,
}

pub(super) fn validate_script_ast(
    script: &ScriptFileAst<'_>,
    db: &ValidationDb<'_>,
    bound: Option<&BoundScriptContext>,
    diags: &mut Vec<Diagnostic>,
) {
    let ctx = CheckCtx {
        script_id: script.id,
        path: script.path,
        raw_lines: &script.raw_lines,
        db,
        bound,
    };
    if db.maps.ok
        && let Some(bound) = bound
    {
        for handler in script.handler_targets {
            match handler.kind {
                ScriptHandlerKind::Init
                | ScriptHandlerKind::NewGame
                | ScriptHandlerKind::EnterRow(_) => {
                    if !bound.maps.contains(&handler.target) {
                        let kind = match handler.kind {
                            ScriptHandlerKind::NewGame => "new_game",
                            ScriptHandlerKind::EnterRow(_) => "enter_row",
                            _ => "init",
                        };
                        diags.push(ctx.error(
                            handler.span,
                            "script.missing_map",
                            format!(
                                "script '{}' declares `{kind}` handler for map '{}' not bound to this script",
                                ctx.script_id, handler.target
                            ),
                            &handler.target,
                            bound.maps.iter().map(String::as_str),
                        ));
                    } else if let ScriptHandlerKind::EnterRow(row) = handler.kind
                        && let Some(map) = db.maps.entries.get(&handler.target)
                        && row >= map.value.height
                    {
                        diags.push(ctx.error(
                            handler.span,
                            "script.out_of_bounds",
                            format!("row {row} is outside map '{}'", handler.target),
                            "",
                            std::iter::empty(),
                        ));
                    }
                }
                ScriptHandlerKind::Activate | ScriptHandlerKind::Touch => {
                    if !bound.actors.contains(&handler.target) {
                        let kind_name = if matches!(handler.kind, ScriptHandlerKind::Activate) {
                            "activate"
                        } else {
                            "touch"
                        };
                        diags.push(ctx.error(
                            handler.span,
                            "script.missing_actor",
                            format!(
                                "script '{}' declares `{kind_name}` handler for actor '{}' not present on bound map(s)",
                                ctx.script_id, handler.target
                            ),
                            &handler.target,
                            bound.actors.iter().map(String::as_str),
                        ));
                    }
                }
                ScriptHandlerKind::Custom(_) => {}
            }
        }
    }
    for (handler, ops) in script.handlers {
        for op in ops {
            check_op(&ctx, handler, op, diags);
        }
    }
}

struct CheckCtx<'a> {
    script_id: &'a str,
    path: &'a Path,
    raw_lines: &'a [&'a str],
    db: &'a ValidationDb<'a>,
    bound: Option<&'a BoundScriptContext>,
}

impl<'a> CheckCtx<'a> {
    fn error<'c, I>(
        &self,
        span: ScriptSpan,
        code: &str,
        message: String,
        missing: &str,
        candidates: I,
    ) -> Diagnostic
    where
        I: IntoIterator<Item = &'c str>,
    {
        let src = self.raw_lines.get(span.line.saturating_sub(1)).copied();
        let mut diag = Diagnostic::error(code, message)
            .with_file(self.path)
            .with_location(span.line, span.column, span.len, src.map(str::to_string));
        if let Some(match_id) = suggest_closest(missing, candidates) {
            diag = diag.with_suggestion(format!("did you mean `{match_id}`?"));
        }
        diag
    }

    fn warning<'c, I>(
        &self,
        span: ScriptSpan,
        code: &str,
        message: String,
        missing: &str,
        candidates: I,
    ) -> Diagnostic
    where
        I: IntoIterator<Item = &'c str>,
    {
        let src = self.raw_lines.get(span.line.saturating_sub(1)).copied();
        let mut diag = Diagnostic::warning(code, message)
            .with_file(self.path)
            .with_location(span.line, span.column, span.len, src.map(str::to_string));
        if let Some(match_id) = suggest_closest(missing, candidates) {
            diag = diag.with_suggestion(format!("did you mean `{match_id}`?"));
        }
        diag
    }
}

fn check_op(
    ctx: &CheckCtx<'_>,
    handler: &(ScriptHandlerKind, String),
    op: &SpannedScriptOp,
    diags: &mut Vec<Diagnostic>,
) {
    let span_for = |arg_idx: usize| op.arg_spans.get(arg_idx).copied().unwrap_or(op.span);
    match &op.kind {
        SpannedOpKind::Leaf(leaf) => match leaf {
            ScriptOp::Say { dialogue_id } => {
                check_dialogue(ctx, span_for(0), dialogue_id, diags);
            }
            ScriptOp::GiveItem { item_id, .. }
            | ScriptOp::TakeItem { item_id, .. }
            | ScriptOp::CountItem { item_id, .. } => {
                check_item(ctx, span_for(0), item_id, diags);
            }
            ScriptOp::EquipItem {
                character_id,
                item_id,
            } => {
                check_character(ctx, span_for(0), character_id, diags);
                check_item(ctx, span_for(1), item_id, diags);
            }
            ScriptOp::GiveItemVar { .. } => {}
            ScriptOp::AddParty { character_id }
            | ScriptOp::RemoveParty { character_id }
            | ScriptOp::SetPartyLeader { character_id }
            | ScriptOp::RenameCharacter { character_id } => {
                check_character(ctx, span_for(0), character_id, diags);
            }
            ScriptOp::Warp { map_id, spawn_id } => {
                check_map_and_spawn(ctx, span_for(0), span_for(1), map_id, spawn_id, diags);
            }
            ScriptOp::MoveActor {
                actor_id,
                tile_x,
                tile_y,
                ..
            } => {
                check_bound_actor(ctx, span_for(0), actor_id, diags);
                check_bound_map_tile(
                    ctx,
                    span_for(1),
                    span_for(2),
                    *tile_x,
                    *tile_y,
                    Some(actor_id),
                    &format!("move_actor(\"{actor_id}\")"),
                    diags,
                );
            }
            ScriptOp::MovePlayer { tile_x, tile_y, .. } => {
                check_bound_map_tile(
                    ctx,
                    span_for(0),
                    span_for(1),
                    *tile_x,
                    *tile_y,
                    None,
                    "move_player",
                    diags,
                );
            }
            ScriptOp::SetActorSprite {
                actor_id,
                sprite_id,
            } => {
                check_bound_actor(ctx, span_for(0), actor_id, diags);
                check_sprite(ctx, span_for(1), sprite_id, diags);
            }
            ScriptOp::FaceActor { actor_id, .. }
            | ScriptOp::SetActorVisible { actor_id, .. }
            | ScriptOp::SetActorSolid { actor_id, .. }
            | ScriptOp::PlayActorAnim { actor_id, .. }
            | ScriptOp::SetActorPose { actor_id, .. }
            | ScriptOp::ResetActorAnim { actor_id }
            | ScriptOp::SetActorPriority { actor_id, .. }
            | ScriptOp::SetActorPalette { actor_id, .. }
            | ScriptOp::SetActorSpeedVar { actor_id, .. }
            | ScriptOp::FaceActorPlayer { actor_id }
            | ScriptOp::MoveActorVector { actor_id, .. }
            | ScriptOp::MoveActorToPlayer { actor_id, .. }
            | ScriptOp::MoveActorVars { actor_id, .. }
            | ScriptOp::GetActorPos { actor_id, .. }
            | ScriptOp::GetActorFacing { actor_id, .. } => {
                check_bound_actor(ctx, span_for(0), actor_id, diags);
            }
            ScriptOp::FaceActorActor {
                actor_id,
                target_actor_id,
            }
            | ScriptOp::MoveActorToActor {
                actor_id,
                target_actor_id,
                ..
            } => {
                check_bound_actor(ctx, span_for(0), actor_id, diags);
                check_bound_actor(ctx, span_for(1), target_actor_id, diags);
            }
            ScriptOp::CopyTiles(copy) => {
                check_bound_copy_tiles(ctx, handler, op.span, &op.arg_spans, *copy, diags);
            }
            ScriptOp::SetEra { era_id } => {
                check_era(ctx, span_for(0), era_id, diags);
            }
            ScriptOp::TravelEra { era_id, spawn_id } => {
                if ctx.db.eras.ok {
                    if let Some(era) = ctx.db.eras.entries.get(era_id) {
                        if let Some(sid) = spawn_id
                            && ctx.db.maps.ok
                            && let Some(map) = ctx.db.maps.entries.get(&era.value.overworld_map)
                            && !map.value.spawns.iter().any(|sp| sp.id == *sid)
                        {
                            diags.push(ctx.error(
                                span_for(1),
                                "script.missing_spawn",
                                format!(
                                    "script '{}' references missing spawn '{}' on era '{}' map '{}'",
                                    ctx.script_id, sid, era_id, era.value.overworld_map
                                ),
                                sid,
                                map.value.spawns.iter().map(|sp| sp.id.as_str()),
                            ));
                        }
                    } else {
                        check_era(ctx, span_for(0), era_id, diags);
                    }
                }
            }
            ScriptOp::StartBattle { .. } | ScriptOp::StartFieldBattle { .. } => {
                let enemies = ctx.db.enemies;
                let bound = ctx.bound.filter(|_| ctx.db.maps.ok);
                let errors = battle_reference_errors(
                    ctx.script_id,
                    leaf,
                    |id| !enemies.ok || enemies.entries.contains_key(id),
                    |id| bound.is_none_or(|b| b.actors.contains(id)),
                );
                for (arg, error) in errors {
                    let span = span_for(arg);
                    let message = error.to_string();
                    diags.push(match &error {
                        ContentError::MissingEnemy { enemy, .. } => ctx.error(
                            span,
                            "script.missing_enemy",
                            message,
                            enemy,
                            enemies.entries.keys().map(String::as_str),
                        ),
                        ContentError::MissingFieldActor { actor, .. } => ctx.error(
                            span,
                            "script.missing_actor",
                            message,
                            actor,
                            bound
                                .into_iter()
                                .flat_map(|b| b.actors.iter().map(String::as_str)),
                        ),
                        _ => unreachable!("unexpected battle reference error"),
                    });
                }
            }
            ScriptOp::StartMinigame { minigame_id } => {
                if ctx.db.minigames.ok && !ctx.db.minigames.entries.contains_key(minigame_id) {
                    diags.push(ctx.error(
                        span_for(0),
                        "script.missing_minigame",
                        format!(
                            "script '{}' references missing minigame '{}'",
                            ctx.script_id, minigame_id
                        ),
                        minigame_id,
                        ctx.db.minigames.entries.keys().map(String::as_str),
                    ));
                }
            }
            ScriptOp::OpenShop { shop_id } => {
                if ctx.db.shops.ok && !ctx.db.shops.entries.contains_key(shop_id) {
                    diags.push(ctx.error(
                        span_for(0),
                        "script.missing_shop",
                        format!(
                            "script '{}' references missing shop '{}'",
                            ctx.script_id, shop_id
                        ),
                        shop_id,
                        ctx.db.shops.entries.keys().map(String::as_str),
                    ));
                }
            }
            ScriptOp::TriggerEnding {
                ending_id: Some(ending_id),
            } if ctx.db.endings.ok && !ctx.db.endings.entries.contains_key(ending_id) => {
                diags.push(ctx.error(
                    span_for(0),
                    "script.missing_ending",
                    format!(
                        "script '{}' references missing ending '{}'",
                        ctx.script_id, ending_id
                    ),
                    ending_id,
                    ctx.db.endings.entries.keys().map(String::as_str),
                ));
            }
            _ => {}
        },
        SpannedOpKind::Choice {
            dialogue_id,
            options,
        } => {
            check_dialogue(ctx, span_for(0), dialogue_id, diags);
            for (_, branch) in options {
                for sub in branch {
                    check_op(ctx, handler, sub, diags);
                }
            }
        }
        SpannedOpKind::If {
            condition,
            then_ops,
            else_ops,
            ..
        } => {
            match condition {
                ScriptCondition::Flag(flag) => {
                    if !ctx.db.known_flags.contains(flag) {
                        diags.push(ctx.warning(
                            span_for(0),
                            "script.unknown_flag",
                            format!(
                                "script '{}' tests flag '{}' which is never declared in flags.json or set via set_flag",
                                ctx.script_id, flag
                            ),
                            flag,
                            ctx.db.known_flags.iter().map(String::as_str),
                        ));
                    }
                }
                ScriptCondition::HasItem { item_id, .. } => {
                    check_item(ctx, span_for(0), item_id, diags);
                }
                ScriptCondition::InParty(character_id) => {
                    check_character(ctx, span_for(0), character_id, diags);
                }
                ScriptCondition::Era(era_id) => {
                    check_era(ctx, span_for(0), era_id, diags);
                }
                ScriptCondition::ActorActive(actor_id) | ScriptCondition::ActorNear(actor_id) => {
                    check_bound_actor(ctx, span_for(0), actor_id, diags);
                }
                ScriptCondition::Var { .. }
                | ScriptCondition::VarCmp { .. }
                | ScriptCondition::HasGold(_)
                | ScriptCondition::InputHeld(_)
                | ScriptCondition::InputPressed(_) => {}
            }
            for sub in then_ops {
                check_op(ctx, handler, sub, diags);
            }
            for sub in else_ops {
                check_op(ctx, handler, sub, diags);
            }
        }
    }
}

fn check_dialogue(
    ctx: &CheckCtx<'_>,
    span: ScriptSpan,
    dialogue_id: &str,
    diags: &mut Vec<Diagnostic>,
) {
    if ctx.db.dialogue.ok && !ctx.db.dialogue.entries.contains_key(dialogue_id) {
        diags.push(ctx.error(
            span,
            "script.missing_dialogue",
            format!(
                "script '{}' references missing dialogue '{}'",
                ctx.script_id, dialogue_id
            ),
            dialogue_id,
            ctx.db.dialogue.entries.keys().map(String::as_str),
        ));
    }
}

fn check_item(ctx: &CheckCtx<'_>, span: ScriptSpan, item_id: &str, diags: &mut Vec<Diagnostic>) {
    if ctx.db.items.ok && !ctx.db.items.entries.contains_key(item_id) {
        diags.push(ctx.error(
            span,
            "script.missing_item",
            format!(
                "script '{}' references missing item '{}'",
                ctx.script_id, item_id
            ),
            item_id,
            ctx.db.items.entries.keys().map(String::as_str),
        ));
    }
}

fn check_character(
    ctx: &CheckCtx<'_>,
    span: ScriptSpan,
    character_id: &str,
    diags: &mut Vec<Diagnostic>,
) {
    if ctx.db.characters.ok && !ctx.db.characters.entries.contains_key(character_id) {
        diags.push(ctx.error(
            span,
            "script.missing_character",
            format!(
                "script '{}' references missing character '{}'",
                ctx.script_id, character_id
            ),
            character_id,
            ctx.db.characters.entries.keys().map(String::as_str),
        ));
    }
}

fn check_era(ctx: &CheckCtx<'_>, span: ScriptSpan, era_id: &str, diags: &mut Vec<Diagnostic>) {
    if ctx.db.eras.ok && !ctx.db.eras.entries.contains_key(era_id) {
        diags.push(ctx.error(
            span,
            "script.missing_era",
            format!(
                "script '{}' references missing era '{}'",
                ctx.script_id, era_id
            ),
            era_id,
            ctx.db.eras.entries.keys().map(String::as_str),
        ));
    }
}

fn check_map_and_spawn(
    ctx: &CheckCtx<'_>,
    map_span: ScriptSpan,
    spawn_span: ScriptSpan,
    map_id: &str,
    spawn_id: &str,
    diags: &mut Vec<Diagnostic>,
) {
    if !ctx.db.maps.ok {
        return;
    }
    let Some(map) = ctx.db.maps.entries.get(map_id) else {
        diags.push(ctx.error(
            map_span,
            "script.missing_map",
            format!(
                "script '{}' warps to missing map '{}'",
                ctx.script_id, map_id
            ),
            map_id,
            ctx.db.maps.entries.keys().map(String::as_str),
        ));
        return;
    };
    if !map.value.spawns.iter().any(|sp| sp.id == spawn_id) {
        diags.push(ctx.error(
            spawn_span,
            "script.missing_spawn",
            format!(
                "script '{}' warps to missing spawn '{}' on map '{}'",
                ctx.script_id, spawn_id, map_id
            ),
            spawn_id,
            map.value.spawns.iter().map(|sp| sp.id.as_str()),
        ));
    }
}

fn check_sprite(
    ctx: &CheckCtx<'_>,
    span: ScriptSpan,
    sprite_id: &str,
    diags: &mut Vec<Diagnostic>,
) {
    if ctx.db.sprites_ok && !ctx.db.known_sprites.contains(sprite_id) {
        diags.push(ctx.error(
            span,
            "script.missing_sprite",
            format!(
                "script '{}' references missing sprite '{}'",
                ctx.script_id, sprite_id
            ),
            sprite_id,
            ctx.db.known_sprites.iter().map(String::as_str),
        ));
    }
}

fn insert_rom_byte_flag_bits(name: &str, out: &mut BTreeSet<String>) {
    if let Some(hex_off) = name.strip_prefix("rom_7f")
        && hex_off.len() == 4
        && hex_off.bytes().all(|b| b.is_ascii_hexdigit())
    {
        for bit in 0..8 {
            out.insert(format!("{name}_b{bit}"));
        }
    }
}

fn check_bound_actor(
    ctx: &CheckCtx<'_>,
    span: ScriptSpan,
    actor_id: &str,
    diags: &mut Vec<Diagnostic>,
) {
    if let Some(bound) = ctx.bound
        && !bound.actors.contains(actor_id)
    {
        diags.push(ctx.warning(
            span,
            "script.unknown_actor",
            format!(
                "script '{}' references actor '{}' not present on bound map(s)",
                ctx.script_id, actor_id
            ),
            actor_id,
            bound.actors.iter().map(String::as_str),
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn check_bound_map_tile(
    ctx: &CheckCtx<'_>,
    x_span: ScriptSpan,
    y_span: ScriptSpan,
    tile_x: u16,
    tile_y: u16,
    actor_filter: Option<&str>,
    label: &str,
    diags: &mut Vec<Diagnostic>,
) {
    if !ctx.db.maps.ok {
        return;
    }
    let Some(bound) = ctx.bound else {
        return;
    };
    let valid_maps: Vec<(&str, &MapDef)> = bound
        .maps
        .iter()
        .filter_map(|map_id| {
            let map = &ctx.db.maps.entries.get(map_id)?.value;
            (map.width > 0 && map.height > 0).then_some((map_id.as_str(), map))
        })
        .collect();
    let scoped_maps: Vec<(&str, &MapDef)> = match actor_filter {
        Some(actor_id) => {
            let matching: Vec<_> = valid_maps
                .iter()
                .copied()
                .filter(|(_, map)| map.actors.iter().any(|a| a.id == actor_id))
                .collect();
            if matching.is_empty() {
                valid_maps
            } else {
                matching
            }
        }
        None => valid_maps,
    };
    for (map_id, map) in scoped_maps {
        if tile_x >= map.width || tile_y >= map.height {
            let coord_span = if tile_x >= map.width { x_span } else { y_span };
            diags.push(ctx.error(
                coord_span,
                "script.out_of_bounds",
                format!(
                    "script '{}' calls `{label}` targeting ({tile_x}, {tile_y}) outside bound map '{map_id}' bounds ({}x{})",
                    ctx.script_id, map.width, map.height
                ),
                "",
                std::iter::empty(),
            ));
        }
    }
}

fn check_bound_copy_tiles(
    ctx: &CheckCtx<'_>,
    handler: &(ScriptHandlerKind, String),
    op_span: ScriptSpan,
    arg_spans: &[ScriptSpan],
    op: AppliedTileCopy,
    diags: &mut Vec<Diagnostic>,
) {
    if !ctx.db.maps.ok {
        return;
    }
    let Some(bound) = ctx.bound else {
        return;
    };
    for map_id in &bound.maps {
        let Some(rec) = ctx.db.maps.entries.get(map_id) else {
            continue;
        };
        let map = &rec.value;
        if !handler.0.applies_to(&handler.1, map) {
            continue;
        }
        if let Err(reason) = validate_tile_copy_op_for_map(map, &op) {
            let err_span = reason
                .argument
                .and_then(|idx| arg_spans.get(idx))
                .copied()
                .unwrap_or(op_span);
            diags.push(ctx.error(
                err_span,
                "script.out_of_bounds",
                format!(
                    "script '{}' calls `copy_tiles` on bound map '{map_id}': {reason}",
                    ctx.script_id
                ),
                "",
                std::iter::empty(),
            ));
        }
    }
}

pub(super) fn build_bound_script_context(
    maps: &LoadedTable<'_, MapDef>,
) -> BTreeMap<String, BoundScriptContext> {
    let mut by_script: BTreeMap<String, BoundScriptContext> = BTreeMap::new();
    for map in maps.entries.values() {
        let Some(script_id) = &map.value.script else {
            continue;
        };
        let entry = by_script.entry(script_id.clone()).or_default();
        entry.maps.insert(map.value.id.clone());
        for actor in &map.value.actors {
            entry.actors.insert(actor.id.clone());
        }
    }
    by_script
}
