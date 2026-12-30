use std::collections::BTreeSet;

use pendulum_schema::TILE_COPY_MASK_ALL;

use crate::diagnostics::suggest_closest;

use super::parser::{ParserCtx, SourceLine};
pub(super) use super::tokens::{
    eol_span, expect_argc_range, parse_bool, parse_call, parse_facing, parse_speed_opt, parse_u8,
    parse_u16, parse_u32, slice_span, unquote,
};
use super::{FieldEnemy, ScriptOp, ScriptSpan, SpannedOpKind, SpannedScriptOp};

pub(super) const DEFAULT_MOVE_SPEED_SUBPX: u16 = 24;

pub(crate) const KNOWN_COMMANDS: &[&str] = &[
    "say",
    "choice",
    "set_flag",
    "set_var",
    "add_var",
    "sub_var",
    "copy_var",
    "set_bits",
    "clear_bits",
    "add_var_var",
    "sub_var_var",
    "and_var",
    "xor_var",
    "shr_var",
    "random_var",
    "get_actor_pos",
    "get_player_pos",
    "get_actor_facing",
    "get_player_facing",
    "give_item",
    "give_item_var",
    "equip_item",
    "take_item",
    "count_item",
    "give_gold",
    "take_gold",
    "warp",
    "play_music",
    "stop_music",
    "set_music_volume",
    "play_sfx",
    "wait",
    "move_actor",
    "move_player",
    "face_actor",
    "face_player",
    "set_actor_visible",
    "set_actor_sprite",
    "set_actor_solid",
    "play_actor_anim",
    "set_actor_pose",
    "reset_actor_anim",
    "set_actor_priority",
    "set_actor_palette",
    "set_actor_speed_var",
    "face_actor_player",
    "face_actor_actor",
    "move_actor_vector",
    "move_player_vector",
    "move_actor_to_actor",
    "move_actor_to_player",
    "move_actor_vars",
    "regroup_party",
    "copy_tiles",
    "camera_pan",
    "camera_scroll",
    "camera_reset",
    "fade_screen",
    "screen_shake",
    "portal_effect",
    "add_party",
    "remove_party",
    "set_party_leader",
    "heal_party",
    "heal_party_hp",
    "heal_party_mp",
    "set_era",
    "travel_era",
    "start_battle",
    "start_field_battle",
    "start_minigame",
    "open_shop",
    "open_party_switch",
    "open_save_menu",
    "rename_character",
    "rename_vehicle",
    "trigger_ending",
    "board_vehicle",
];

pub(super) const KNOWN_FACINGS: &[&str] = &["up", "down", "left", "right"];

pub(super) fn parse_statement(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
) -> Option<SpannedScriptOp> {
    let (name, args) = parse_call(ctx, line, line.code)?;
    let arg_spans: Vec<ScriptSpan> = args.iter().map(|a| slice_span(line, a)).collect();
    let op = match name {
        "say" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::Say {
                dialogue_id: unquote(ctx, line, args[0])?,
            }
        }
        "set_flag" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SetFlag {
                flag: unquote(ctx, line, args[0])?,
                value: parse_bool(ctx, line, args[1])?,
            }
        }
        "set_var" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SetVar {
                name: unquote(ctx, line, args[0])?,
                value: parse_u16(ctx, line, "variable value", args[1])?,
            }
        }
        "add_var" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::AddVar {
                name: unquote(ctx, line, args[0])?,
                delta: parse_u16(ctx, line, "variable delta", args[1])?,
            }
        }
        "sub_var" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SubVar {
                name: unquote(ctx, line, args[0])?,
                delta: parse_u16(ctx, line, "variable delta", args[1])?,
            }
        }
        "copy_var" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::CopyVar {
                dst: unquote(ctx, line, args[0])?,
                src: unquote(ctx, line, args[1])?,
            }
        }
        "set_bits" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SetBits {
                name: unquote(ctx, line, args[0])?,
                mask: parse_u16(ctx, line, "bit mask", args[1])?,
            }
        }
        "clear_bits" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::ClearBits {
                name: unquote(ctx, line, args[0])?,
                mask: parse_u16(ctx, line, "bit mask", args[1])?,
            }
        }
        "add_var_var" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::AddVarVar {
                dst: unquote(ctx, line, args[0])?,
                src: unquote(ctx, line, args[1])?,
            }
        }
        "sub_var_var" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SubVarVar {
                dst: unquote(ctx, line, args[0])?,
                src: unquote(ctx, line, args[1])?,
            }
        }
        "and_var" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::AndVar {
                name: unquote(ctx, line, args[0])?,
                mask: parse_u16(ctx, line, "bit mask", args[1])?,
            }
        }
        "xor_var" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::XorVar {
                name: unquote(ctx, line, args[0])?,
                mask: parse_u16(ctx, line, "bit mask", args[1])?,
            }
        }
        "shr_var" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::ShrVar {
                name: unquote(ctx, line, args[0])?,
                shift: parse_u8(ctx, line, "shift count", args[1])?,
            }
        }
        "random_var" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::RandomVar {
                name: unquote(ctx, line, args[0])?,
            }
        }
        "get_actor_pos" => {
            expect_argc(ctx, line, name, &args, 3)?;
            ScriptOp::GetActorPos {
                actor_id: unquote(ctx, line, args[0])?,
                dst_x: unquote(ctx, line, args[1])?,
                dst_y: unquote(ctx, line, args[2])?,
            }
        }
        "get_player_pos" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::GetPlayerPos {
                dst_x: unquote(ctx, line, args[0])?,
                dst_y: unquote(ctx, line, args[1])?,
            }
        }
        "get_actor_facing" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::GetActorFacing {
                actor_id: unquote(ctx, line, args[0])?,
                dst: unquote(ctx, line, args[1])?,
            }
        }
        "get_player_facing" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::GetPlayerFacing {
                dst: unquote(ctx, line, args[0])?,
            }
        }
        "give_item" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::GiveItem {
                item_id: unquote(ctx, line, args[0])?,
                count: parse_u16(ctx, line, "item count", args[1])?,
            }
        }
        "give_item_var" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::GiveItemVar {
                var_name: unquote(ctx, line, args[0])?,
            }
        }
        "equip_item" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::EquipItem {
                character_id: unquote(ctx, line, args[0])?,
                item_id: unquote(ctx, line, args[1])?,
            }
        }
        "take_item" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::TakeItem {
                item_id: unquote(ctx, line, args[0])?,
                count: parse_u16(ctx, line, "item count", args[1])?,
            }
        }
        "count_item" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::CountItem {
                item_id: unquote(ctx, line, args[0])?,
                dst_var: unquote(ctx, line, args[1])?,
            }
        }
        "give_gold" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::GiveGold {
                amount: parse_u32(ctx, line, "gold amount", args[0])?,
            }
        }
        "take_gold" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::TakeGold {
                amount: parse_u32(ctx, line, "gold amount", args[0])?,
            }
        }
        "warp" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::Warp {
                map_id: unquote(ctx, line, args[0])?,
                spawn_id: unquote(ctx, line, args[1])?,
            }
        }
        "play_music" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::PlayMusic {
                track_id: unquote(ctx, line, args[0])?,
            }
        }
        "stop_music" => {
            expect_argc(ctx, line, name, &args, 0)?;
            ScriptOp::StopMusic
        }
        "set_music_volume" => {
            expect_argc_range(ctx, line, name, &args, 1, 2)?;
            let volume_pct = parse_u8(ctx, line, "volume_pct", args[0])?;
            if volume_pct > 100 {
                ctx.push_error(
                    "script.syntax",
                    slice_span(line, args[0]),
                    line.raw,
                    format!("music volume percentage `{volume_pct}` exceeds 100"),
                    Some("use an integer in 0..=100".to_string()),
                );
                return None;
            }
            let ticks = match args.get(1) {
                Some(&tok) => parse_u16(ctx, line, "ticks", tok)?,
                None => 0,
            };
            ScriptOp::SetMusicVolume { volume_pct, ticks }
        }
        "play_sfx" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::PlaySfx {
                sfx_id: unquote(ctx, line, args[0])?,
            }
        }
        "wait" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::Wait {
                ticks: parse_u16(ctx, line, "wait tick count", args[0])?,
            }
        }
        "move_actor" => {
            expect_argc_range(ctx, line, name, &args, 3, 4)?;
            ScriptOp::MoveActor {
                actor_id: unquote(ctx, line, args[0])?,
                tile_x: parse_u16(ctx, line, "tile_x", args[1])?,
                tile_y: parse_u16(ctx, line, "tile_y", args[2])?,
                speed_subpx: parse_speed_opt(ctx, line, args.get(3).copied())?,
            }
        }
        "move_player" => {
            expect_argc_range(ctx, line, name, &args, 2, 3)?;
            ScriptOp::MovePlayer {
                tile_x: parse_u16(ctx, line, "tile_x", args[0])?,
                tile_y: parse_u16(ctx, line, "tile_y", args[1])?,
                speed_subpx: parse_speed_opt(ctx, line, args.get(2).copied())?,
            }
        }
        "face_actor" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::FaceActor {
                actor_id: unquote(ctx, line, args[0])?,
                facing: parse_facing(ctx, line, args[1])?,
            }
        }
        "face_player" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::FacePlayer {
                facing: parse_facing(ctx, line, args[0])?,
            }
        }
        "set_actor_visible" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SetActorVisible {
                actor_id: unquote(ctx, line, args[0])?,
                visible: parse_bool(ctx, line, args[1])?,
            }
        }
        "set_actor_sprite" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SetActorSprite {
                actor_id: unquote(ctx, line, args[0])?,
                sprite_id: unquote(ctx, line, args[1])?,
            }
        }
        "set_actor_solid" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SetActorSolid {
                actor_id: unquote(ctx, line, args[0])?,
                solid: parse_bool(ctx, line, args[1])?,
            }
        }
        "play_actor_anim" => {
            expect_argc(ctx, line, name, &args, 3)?;
            ScriptOp::PlayActorAnim {
                actor_id: unquote(ctx, line, args[0])?,
                anim_id: parse_u8(ctx, line, "anim_id", args[1])?,
                looping: parse_bool(ctx, line, args[2])?,
            }
        }
        "set_actor_pose" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SetActorPose {
                actor_id: unquote(ctx, line, args[0])?,
                pose_id: parse_u8(ctx, line, "pose_id", args[1])?,
            }
        }
        "reset_actor_anim" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::ResetActorAnim {
                actor_id: unquote(ctx, line, args[0])?,
            }
        }
        "set_actor_priority" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SetActorPriority {
                actor_id: unquote(ctx, line, args[0])?,
                priority: parse_u8(ctx, line, "priority", args[1])?,
            }
        }
        "set_actor_palette" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SetActorPalette {
                actor_id: unquote(ctx, line, args[0])?,
                palette_slot: parse_u8(ctx, line, "palette_slot", args[1])?,
            }
        }
        "set_actor_speed_var" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::SetActorSpeedVar {
                actor_id: unquote(ctx, line, args[0])?,
                var_name: unquote(ctx, line, args[1])?,
            }
        }
        "face_actor_player" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::FaceActorPlayer {
                actor_id: unquote(ctx, line, args[0])?,
            }
        }
        "face_actor_actor" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::FaceActorActor {
                actor_id: unquote(ctx, line, args[0])?,
                target_actor_id: unquote(ctx, line, args[1])?,
            }
        }
        "move_actor_vector" => {
            expect_argc_range(ctx, line, name, &args, 3, 4)?;
            ScriptOp::MoveActorVector {
                actor_id: unquote(ctx, line, args[0])?,
                angle: parse_u8(ctx, line, "angle", args[1])?,
                steps: parse_u8(ctx, line, "steps", args[2])?,
                speed_subpx: parse_speed_opt(ctx, line, args.get(3).copied())?,
            }
        }
        "move_player_vector" => {
            expect_argc_range(ctx, line, name, &args, 2, 3)?;
            ScriptOp::MovePlayerVector {
                angle: parse_u8(ctx, line, "angle", args[0])?,
                steps: parse_u8(ctx, line, "steps", args[1])?,
                speed_subpx: parse_speed_opt(ctx, line, args.get(2).copied())?,
            }
        }
        "move_actor_to_actor" => {
            expect_argc_range(ctx, line, name, &args, 2, 3)?;
            ScriptOp::MoveActorToActor {
                actor_id: unquote(ctx, line, args[0])?,
                target_actor_id: unquote(ctx, line, args[1])?,
                speed_subpx: parse_speed_opt(ctx, line, args.get(2).copied())?,
            }
        }
        "move_actor_to_player" => {
            expect_argc_range(ctx, line, name, &args, 1, 2)?;
            ScriptOp::MoveActorToPlayer {
                actor_id: unquote(ctx, line, args[0])?,
                speed_subpx: parse_speed_opt(ctx, line, args.get(1).copied())?,
            }
        }
        "move_actor_vars" => {
            expect_argc_range(ctx, line, name, &args, 3, 4)?;
            ScriptOp::MoveActorVars {
                actor_id: unquote(ctx, line, args[0])?,
                x_var: unquote(ctx, line, args[1])?,
                y_var: unquote(ctx, line, args[2])?,
                speed_subpx: parse_speed_opt(ctx, line, args.get(3).copied())?,
            }
        }
        "regroup_party" => {
            expect_argc(ctx, line, name, &args, 0)?;
            ScriptOp::RegroupParty
        }
        "copy_tiles" => {
            expect_argc(ctx, line, name, &args, 7)?;
            let src_x = parse_u16(ctx, line, "src_x", args[0])?;
            let src_y = parse_u16(ctx, line, "src_y", args[1])?;
            let width = parse_u16(ctx, line, "width", args[2])?;
            if width == 0 {
                ctx.push_error(
                    "script.syntax",
                    slice_span(line, args[2]),
                    line.raw,
                    "copy_tiles width must be >= 1",
                    Some("use a positive integer width".to_string()),
                );
                return None;
            }
            let height = parse_u16(ctx, line, "height", args[3])?;
            if height == 0 {
                ctx.push_error(
                    "script.syntax",
                    slice_span(line, args[3]),
                    line.raw,
                    "copy_tiles height must be >= 1",
                    Some("use a positive integer height".to_string()),
                );
                return None;
            }
            let dst_x = parse_u16(ctx, line, "dst_x", args[4])?;
            let dst_y = parse_u16(ctx, line, "dst_y", args[5])?;
            let mask = parse_u8(ctx, line, "layer mask", args[6])?;
            if mask == 0 || (mask & !TILE_COPY_MASK_ALL) != 0 {
                ctx.push_error(
                    "script.syntax",
                    slice_span(line, args[6]),
                    line.raw,
                    format!("copy_tiles mask `{mask}` must be in 1..={TILE_COPY_MASK_ALL}"),
                    Some("bitmask: 1=bg1, 2=bg2, 4=bg3, 8=collision".to_string()),
                );
                return None;
            }
            ScriptOp::CopyTiles(super::AppliedTileCopy {
                src_x,
                src_y,
                width,
                height,
                dst_x,
                dst_y,
                mask,
            })
        }
        "camera_pan" => {
            expect_argc(ctx, line, name, &args, 3)?;
            ScriptOp::CameraPan {
                tile_x: parse_u16(ctx, line, "tile_x", args[0])?,
                tile_y: parse_u16(ctx, line, "tile_y", args[1])?,
                ticks: parse_u16(ctx, line, "ticks", args[2])?,
            }
        }
        "camera_scroll" => {
            if args.len() != 2 && args.len() != 3 {
                ctx.push_error(
                    "script.syntax",
                    slice_span(line, line.code),
                    line.raw,
                    format!(
                        "`camera_scroll` expects 2 or 3 argument(s), got {}",
                        args.len()
                    ),
                    Some("signature: camera_scroll(tile_x, tile_y[, ticks])".to_string()),
                );
                return None;
            }
            let tile_x = parse_u16(ctx, line, "tile_x", args[0])?;
            let tile_y = parse_u16(ctx, line, "tile_y", args[1])?;
            let ticks = if args.len() == 3 {
                Some(parse_u16(ctx, line, "ticks", args[2])?)
            } else {
                None
            };
            ScriptOp::CameraScroll {
                tile_x,
                tile_y,
                ticks,
            }
        }
        "camera_reset" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::CameraReset {
                ticks: parse_u16(ctx, line, "ticks", args[0])?,
            }
        }
        "fade_screen" => {
            if args.len() != 2 && args.len() != 5 {
                ctx.push_error(
                    "script.syntax",
                    slice_span(line, line.code),
                    line.raw,
                    format!(
                        "`fade_screen` expects 2 or 5 argument(s), got {}",
                        args.len()
                    ),
                    Some("signature: fade_screen(alpha_pct, ticks[, r, g, b])".to_string()),
                );
                return None;
            }
            let alpha_pct = parse_u8(ctx, line, "fade alpha percentage", args[0])?;
            if alpha_pct > 100 {
                ctx.push_error(
                    "script.syntax",
                    slice_span(line, args[0]),
                    line.raw,
                    format!("fade alpha percentage `{alpha_pct}` exceeds 100"),
                    Some("use an integer in 0..=100".to_string()),
                );
                return None;
            }
            let ticks = parse_u16(ctx, line, "ticks", args[1])?;
            let color = if args.len() == 5 {
                [
                    parse_u8(ctx, line, "fade red channel", args[2])?,
                    parse_u8(ctx, line, "fade green channel", args[3])?,
                    parse_u8(ctx, line, "fade blue channel", args[4])?,
                ]
            } else {
                [0, 0, 0]
            };
            ScriptOp::FadeScreen {
                alpha_pct,
                ticks,
                color,
            }
        }
        "screen_shake" => {
            expect_argc(ctx, line, name, &args, 2)?;
            ScriptOp::ScreenShake {
                intensity_px: parse_u8(ctx, line, "shake intensity_px", args[0])?,
                ticks: parse_u16(ctx, line, "ticks", args[1])?,
            }
        }
        "portal_effect" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::PortalEffect {
                ticks: parse_u16(ctx, line, "ticks", args[0])?,
            }
        }
        "add_party" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::AddParty {
                character_id: unquote(ctx, line, args[0])?,
            }
        }
        "remove_party" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::RemoveParty {
                character_id: unquote(ctx, line, args[0])?,
            }
        }
        "set_party_leader" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::SetPartyLeader {
                character_id: unquote(ctx, line, args[0])?,
            }
        }
        "heal_party" => {
            expect_argc(ctx, line, name, &args, 0)?;
            ScriptOp::HealParty
        }
        "heal_party_hp" => {
            expect_argc(ctx, line, name, &args, 0)?;
            ScriptOp::HealPartyHp
        }
        "heal_party_mp" => {
            expect_argc(ctx, line, name, &args, 0)?;
            ScriptOp::HealPartyMp
        }
        "set_era" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::SetEra {
                era_id: unquote(ctx, line, args[0])?,
            }
        }
        "travel_era" => {
            expect_argc_range(ctx, line, name, &args, 1, 2)?;
            let era_id = unquote(ctx, line, args[0])?;
            let spawn_id = match args.get(1) {
                Some(&tok) => Some(unquote(ctx, line, tok)?),
                None => None,
            };
            ScriptOp::TravelEra { era_id, spawn_id }
        }
        "start_battle" => {
            expect_argc_range(ctx, line, name, &args, 2, 5)?;
            let encounter_id = unquote(ctx, line, args[0])?;
            let mut enemies = Vec::with_capacity(args.len() - 1);
            for arg in &args[1..] {
                enemies.push(unquote(ctx, line, arg)?);
            }
            ScriptOp::StartBattle {
                encounter_id,
                enemies,
            }
        }
        "start_field_battle" => parse_field_battle(ctx, line, &args)?,
        "start_minigame" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::StartMinigame {
                minigame_id: unquote(ctx, line, args[0])?,
            }
        }
        "open_shop" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::OpenShop {
                shop_id: unquote(ctx, line, args[0])?,
            }
        }
        "open_party_switch" => {
            expect_argc(ctx, line, name, &args, 0)?;
            ScriptOp::OpenPartySwitch
        }
        "open_save_menu" => {
            expect_argc(ctx, line, name, &args, 0)?;
            ScriptOp::OpenSaveMenu
        }
        "rename_character" => {
            expect_argc(ctx, line, name, &args, 1)?;
            ScriptOp::RenameCharacter {
                character_id: unquote(ctx, line, args[0])?,
            }
        }
        "rename_vehicle" => {
            expect_argc(ctx, line, name, &args, 0)?;
            ScriptOp::RenameVehicle
        }
        "board_vehicle" => {
            expect_argc(ctx, line, name, &args, 0)?;
            ScriptOp::BoardVehicle
        }
        "trigger_ending" => {
            expect_argc_range(ctx, line, name, &args, 0, 1)?;
            let ending_id = match args.first() {
                Some(&tok) => Some(unquote(ctx, line, tok)?),
                None => None,
            };
            ScriptOp::TriggerEnding { ending_id }
        }
        other => {
            let suggestion = suggest_closest(other, KNOWN_COMMANDS.iter().copied())
                .map(|m| format!("did you mean `{m}`?"));
            ctx.push_error(
                "script.unknown_command",
                slice_span(line, name),
                line.raw,
                format!("unknown script command `{other}`"),
                suggestion,
            );
            return None;
        }
    };

    Some(SpannedScriptOp {
        kind: SpannedOpKind::Leaf(op),
        span: slice_span(line, line.code),
        arg_spans,
    })
}

fn parse_field_battle(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    args: &[&str],
) -> Option<ScriptOp> {
    let mut group = args.get(1..).unwrap_or_default();
    let mut removed_slots = None;
    if let Some((arg, rest)) = group.split_last()
        && let Some(("removed_slots", value)) = arg
            .split_once('=')
            .map(|(key, value)| (key.trim(), value.trim()))
    {
        let name = unquote(ctx, line, value)?;
        if name.trim().is_empty() {
            ctx.push_error(
                "script.syntax",
                slice_span(line, arg),
                line.raw,
                "removed_slots needs a variable name",
                None,
            );
            return None;
        }
        removed_slots = Some(name);
        group = rest;
    }
    let (triples, remainder) = group.as_chunks::<3>();
    if triples.is_empty() || !remainder.is_empty() {
        ctx.push_error(
            "script.syntax",
            slice_span(line, line.code),
            line.raw,
            "`start_field_battle` expects an encounter ID and one or more actor, enemy, slot triples",
            None,
        );
        return None;
    }
    let encounter_id = unquote(ctx, line, args[0])?;
    let mut candidates = Vec::with_capacity(triples.len());
    let mut actors = BTreeSet::new();
    for &[actor, enemy, slot_token] in triples {
        let actor_id = unquote(ctx, line, actor)?;
        if !actors.insert(actor) {
            ctx.push_error(
                "script.syntax",
                slice_span(line, actor),
                line.raw,
                format!("duplicate field battle actor `{actor_id}`"),
                None,
            );
            return None;
        }
        let enemy_id = unquote(ctx, line, enemy)?;
        let slot = parse_u8(ctx, line, "field battle slot", slot_token)?;
        if slot > 7 {
            ctx.push_error(
                "script.syntax",
                slice_span(line, slot_token),
                line.raw,
                format!("field battle slot `{slot}` must be in 0..=7"),
                None,
            );
            return None;
        }
        candidates.push(FieldEnemy {
            actor_id,
            enemy_id,
            slot,
        });
    }
    Some(ScriptOp::StartFieldBattle {
        encounter_id,
        candidates,
        removed_slots,
    })
}

pub(super) fn expect_argc(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    name: &str,
    args: &[&str],
    expected: usize,
) -> Option<()> {
    if args.len() != expected {
        ctx.push_error(
            "script.syntax",
            slice_span(line, line.code),
            line.raw,
            format!(
                "`{name}` expects {expected} argument(s), got {}",
                args.len()
            ),
            None,
        );
        return None;
    }
    Some(())
}
