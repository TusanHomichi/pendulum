use std::collections::BTreeMap;

use thiserror::Error;

const DEFAULT_MOVE_SPEED_SUBPX: u16 = 24;

/// Event trigger category matching Pendulum's cooperative actor script model.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ScriptHandlerKind {
    Init,
    Activate,
    Touch,
    Custom(String),
}

/// Conditional predicate evaluated by `.script` `if` statements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptCondition {
    Flag(String),
    HasItem { item_id: String, min_count: u16 },
    InParty(String),
    HasGold(u32),
    Era(String),
}

/// One selectable branch inside a `choice("dialogue_id") { ... }` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptChoiceOption {
    pub label: String,
    pub ops: Vec<ScriptOp>,
}

/// Deterministic VM instruction compiled from a human-readable `.script` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptOp {
    Say {
        dialogue_id: String,
    },
    Choice {
        dialogue_id: String,
        options: Vec<ScriptChoiceOption>,
    },
    SetFlag {
        flag: String,
        value: bool,
    },
    GiveItem {
        item_id: String,
        count: u16,
    },
    TakeItem {
        item_id: String,
        count: u16,
    },
    GiveGold {
        amount: u32,
    },
    TakeGold {
        amount: u32,
    },
    Warp {
        map_id: String,
        spawn_id: String,
    },
    PlayMusic {
        track_id: String,
    },
    StopMusic,
    PlaySfx {
        sfx_id: String,
    },
    Wait {
        ticks: u16,
    },
    MoveActor {
        actor_id: String,
        tile_x: u16,
        tile_y: u16,
        speed_subpx: u16,
    },
    MovePlayer {
        tile_x: u16,
        tile_y: u16,
        speed_subpx: u16,
    },
    FaceActor {
        actor_id: String,
        facing: String,
    },
    FacePlayer {
        facing: String,
    },
    SetActorVisible {
        actor_id: String,
        visible: bool,
    },
    CameraPan {
        tile_x: u16,
        tile_y: u16,
        ticks: u16,
    },
    CameraReset {
        ticks: u16,
    },
    FadeScreen {
        alpha_pct: u8,
        ticks: u16,
        color: [u8; 3],
    },
    ScreenShake {
        intensity_px: u8,
        ticks: u16,
    },
    PortalEffect {
        ticks: u16,
    },
    AddParty {
        character_id: String,
    },
    RemoveParty {
        character_id: String,
    },
    SetPartyLeader {
        character_id: String,
    },
    HealParty,
    SetEra {
        era_id: String,
    },
    TravelEra {
        era_id: String,
        spawn_id: Option<String>,
    },
    StartBattle {
        encounter_id: String,
        enemies: Vec<String>,
    },
    StartMinigame {
        minigame_id: String,
    },
    OpenShop {
        shop_id: String,
    },
    TriggerEnding {
        ending_id: Option<String>,
    },
    BoardVehicle,
    If {
        condition: ScriptCondition,
        negated: bool,
        then_ops: Vec<ScriptOp>,
        else_ops: Vec<ScriptOp>,
    },
}

/// Compiled event script containing handlers keyed by `(kind, target_id)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptProgram {
    handlers: BTreeMap<(ScriptHandlerKind, String), Vec<ScriptOp>>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ScriptError {
    #[error("line {line}: {message}")]
    Syntax { line: usize, message: String },
}

impl ScriptProgram {
    pub fn handler(&self, kind: &ScriptHandlerKind, target: &str) -> Option<&[ScriptOp]> {
        self.handlers
            .get(&(kind.clone(), target.to_string()))
            .map(Vec::as_slice)
    }

    pub fn handlers(&self) -> &BTreeMap<(ScriptHandlerKind, String), Vec<ScriptOp>> {
        &self.handlers
    }

    pub fn parse(source: &str) -> Result<Self, ScriptError> {
        let lines: Vec<(usize, &str)> = source
            .lines()
            .enumerate()
            .map(|(idx, line)| (idx + 1, strip_comment(line).trim()))
            .filter(|(_, line)| !line.is_empty())
            .collect();

        let mut cursor = 0;
        let mut handlers = BTreeMap::new();

        while cursor < lines.len() {
            let (line_no, line) = lines[cursor];
            let Some(rest) = line.strip_prefix("handler ") else {
                return Err(ScriptError::Syntax {
                    line: line_no,
                    message: format!("expected `handler <kind>(\"target\") {{`, got `{line}`"),
                });
            };
            let rest = rest.trim();
            let Some(header) = rest.strip_suffix('{') else {
                return Err(ScriptError::Syntax {
                    line: line_no,
                    message: "handler header must end with `{`".to_string(),
                });
            };
            let (kind_str, args) = parse_call(line_no, header.trim())?;
            if args.len() != 1 {
                return Err(ScriptError::Syntax {
                    line: line_no,
                    message: "handler expects exactly 1 string target argument".to_string(),
                });
            }
            let target = unquote(line_no, args[0])?;
            let kind = match kind_str {
                "init" => ScriptHandlerKind::Init,
                "activate" => ScriptHandlerKind::Activate,
                "touch" => ScriptHandlerKind::Touch,
                other => ScriptHandlerKind::Custom(other.to_string()),
            };

            cursor += 1;
            let (ops, closed_with_else) = parse_block(&lines, &mut cursor, false)?;
            if closed_with_else {
                return Err(ScriptError::Syntax {
                    line: lines[cursor - 1].0,
                    message: "unexpected `else` at handler block boundary".to_string(),
                });
            }
            handlers.insert((kind, target), ops);
        }

        Ok(Self { handlers })
    }
}

fn parse_block(
    lines: &[(usize, &str)],
    cursor: &mut usize,
    allow_else: bool,
) -> Result<(Vec<ScriptOp>, bool), ScriptError> {
    let mut ops = Vec::new();
    while *cursor < lines.len() {
        let (line_no, line) = lines[*cursor];
        if line == "}" {
            *cursor += 1;
            return Ok((ops, false));
        }
        if line == "} else {" {
            if !allow_else {
                return Err(ScriptError::Syntax {
                    line: line_no,
                    message: "unexpected `} else {` outside an `if` block".to_string(),
                });
            }
            *cursor += 1;
            return Ok((ops, true));
        }

        if let Some(cond_rest) = line.strip_prefix("if ") {
            let cond_header =
                cond_rest
                    .trim()
                    .strip_suffix('{')
                    .ok_or_else(|| ScriptError::Syntax {
                        line: line_no,
                        message: "`if` statement must end with `{`".to_string(),
                    })?;
            let cond_trim = cond_header.trim();
            let (negated, call_expr) = match cond_trim.strip_prefix("not") {
                Some(after) if after.starts_with(char::is_whitespace) => (true, after.trim()),
                _ => (false, cond_trim),
            };
            let condition = parse_condition(line_no, call_expr)?;
            *cursor += 1;
            let (then_ops, has_else) = parse_block(lines, cursor, true)?;
            let else_ops = if has_else {
                let (else_body, extra_else) = parse_block(lines, cursor, false)?;
                if extra_else {
                    return Err(ScriptError::Syntax {
                        line: line_no,
                        message: "duplicate `else` block".to_string(),
                    });
                }
                else_body
            } else {
                Vec::new()
            };
            ops.push(ScriptOp::If {
                condition,
                negated,
                then_ops,
                else_ops,
            });
            continue;
        }

        if let Some(choice_rest) = line.strip_prefix("choice")
            && choice_rest.trim_start().starts_with('(')
        {
            let header = line.strip_suffix('{').ok_or_else(|| ScriptError::Syntax {
                line: line_no,
                message: "`choice` block header must end with `{`".to_string(),
            })?;
            let (fn_name, args) = parse_call(line_no, header.trim())?;
            if fn_name != "choice" || args.len() != 1 {
                return Err(ScriptError::Syntax {
                    line: line_no,
                    message: "`choice` expects exactly 1 dialogue_id string argument".to_string(),
                });
            }
            let dialogue_id = unquote(line_no, args[0])?;
            *cursor += 1;
            let options = parse_choice_block(lines, cursor, line_no)?;
            ops.push(ScriptOp::Choice {
                dialogue_id,
                options,
            });
            continue;
        }

        let op = parse_statement(line_no, line)?;
        ops.push(op);
        *cursor += 1;
    }

    Err(ScriptError::Syntax {
        line: lines.last().map_or(1, |(n, _)| *n),
        message: "unclosed block: expected `}`".to_string(),
    })
}

fn parse_condition(line_no: usize, call_expr: &str) -> Result<ScriptCondition, ScriptError> {
    let (fn_name, args) = parse_call(line_no, call_expr)?;
    match fn_name {
        "flag" => {
            expect_argc(line_no, fn_name, &args, 1)?;
            Ok(ScriptCondition::Flag(unquote(line_no, args[0])?))
        }
        "has_item" => {
            expect_argc_range(line_no, fn_name, &args, 1, 2)?;
            let item_id = unquote(line_no, args[0])?;
            let min_count = match args.get(1) {
                Some(&tok) => {
                    let count = parse_u16(line_no, "min_count", tok)?;
                    if count == 0 {
                        return Err(ScriptError::Syntax {
                            line: line_no,
                            message: "`has_item` min_count must be >= 1".to_string(),
                        });
                    }
                    count
                }
                None => 1,
            };
            Ok(ScriptCondition::HasItem { item_id, min_count })
        }
        "in_party" => {
            expect_argc(line_no, fn_name, &args, 1)?;
            Ok(ScriptCondition::InParty(unquote(line_no, args[0])?))
        }
        "has_gold" => {
            expect_argc(line_no, fn_name, &args, 1)?;
            Ok(ScriptCondition::HasGold(parse_u32(
                line_no,
                "gold amount",
                args[0],
            )?))
        }
        "era" => {
            expect_argc(line_no, fn_name, &args, 1)?;
            Ok(ScriptCondition::Era(unquote(line_no, args[0])?))
        }
        _ => Err(ScriptError::Syntax {
            line: line_no,
            message: format!(
                "unsupported `if` condition `{fn_name}`; expected `flag`, `has_item`, `in_party`, `has_gold`, or `era`"
            ),
        }),
    }
}

fn parse_choice_block(
    lines: &[(usize, &str)],
    cursor: &mut usize,
    choice_line_no: usize,
) -> Result<Vec<ScriptChoiceOption>, ScriptError> {
    let mut options = Vec::new();
    while *cursor < lines.len() {
        let (line_no, line) = lines[*cursor];
        if line == "}" {
            *cursor += 1;
            if !(2..=8).contains(&options.len()) {
                return Err(ScriptError::Syntax {
                    line: choice_line_no,
                    message: format!(
                        "`choice` block requires 2..=8 `option(...)` branches, got {}",
                        options.len()
                    ),
                });
            }
            return Ok(options);
        }
        if line == "} else {" {
            return Err(ScriptError::Syntax {
                line: line_no,
                message: "unexpected `} else {` inside `choice` block".to_string(),
            });
        }
        let header = line.strip_suffix('{').ok_or_else(|| ScriptError::Syntax {
            line: line_no,
            message: format!("expected `option(\"label\") {{` inside `choice` block, got `{line}`"),
        })?;
        let (fn_name, args) = parse_call(line_no, header.trim())?;
        if fn_name != "option" || args.len() != 1 {
            return Err(ScriptError::Syntax {
                line: line_no,
                message: "expected `option(\"label\") {` inside `choice` block".to_string(),
            });
        }
        let label = unquote(line_no, args[0])?;
        if label.trim().is_empty() {
            return Err(ScriptError::Syntax {
                line: line_no,
                message: "`option` label must not be empty".to_string(),
            });
        }
        *cursor += 1;
        let (ops, closed_with_else) = parse_block(lines, cursor, false)?;
        if closed_with_else {
            return Err(ScriptError::Syntax {
                line: lines[*cursor - 1].0,
                message: "unexpected `else` at `option` block boundary".to_string(),
            });
        }
        options.push(ScriptChoiceOption { label, ops });
    }

    Err(ScriptError::Syntax {
        line: lines.last().map_or(choice_line_no, |(n, _)| *n),
        message: "unclosed `choice` block: expected `}`".to_string(),
    })
}

fn parse_statement(line_no: usize, line: &str) -> Result<ScriptOp, ScriptError> {
    let (name, args) = parse_call(line_no, line)?;
    match name {
        "say" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::Say {
                dialogue_id: unquote(line_no, args[0])?,
            })
        }
        "set_flag" => {
            expect_argc(line_no, name, &args, 2)?;
            Ok(ScriptOp::SetFlag {
                flag: unquote(line_no, args[0])?,
                value: parse_bool(line_no, args[1])?,
            })
        }
        "give_item" => {
            expect_argc(line_no, name, &args, 2)?;
            Ok(ScriptOp::GiveItem {
                item_id: unquote(line_no, args[0])?,
                count: parse_u16(line_no, "item count", args[1])?,
            })
        }
        "take_item" => {
            expect_argc(line_no, name, &args, 2)?;
            Ok(ScriptOp::TakeItem {
                item_id: unquote(line_no, args[0])?,
                count: parse_u16(line_no, "item count", args[1])?,
            })
        }
        "give_gold" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::GiveGold {
                amount: parse_u32(line_no, "gold amount", args[0])?,
            })
        }
        "take_gold" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::TakeGold {
                amount: parse_u32(line_no, "gold amount", args[0])?,
            })
        }
        "warp" => {
            expect_argc(line_no, name, &args, 2)?;
            Ok(ScriptOp::Warp {
                map_id: unquote(line_no, args[0])?,
                spawn_id: unquote(line_no, args[1])?,
            })
        }
        "play_music" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::PlayMusic {
                track_id: unquote(line_no, args[0])?,
            })
        }
        "stop_music" => {
            expect_argc(line_no, name, &args, 0)?;
            Ok(ScriptOp::StopMusic)
        }
        "play_sfx" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::PlaySfx {
                sfx_id: unquote(line_no, args[0])?,
            })
        }
        "wait" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::Wait {
                ticks: parse_u16(line_no, "wait tick count", args[0])?,
            })
        }
        "move_actor" => {
            expect_argc_range(line_no, name, &args, 3, 4)?;
            Ok(ScriptOp::MoveActor {
                actor_id: unquote(line_no, args[0])?,
                tile_x: parse_u16(line_no, "tile_x", args[1])?,
                tile_y: parse_u16(line_no, "tile_y", args[2])?,
                speed_subpx: parse_speed_opt(line_no, args.get(3).copied())?,
            })
        }
        "move_player" => {
            expect_argc_range(line_no, name, &args, 2, 3)?;
            Ok(ScriptOp::MovePlayer {
                tile_x: parse_u16(line_no, "tile_x", args[0])?,
                tile_y: parse_u16(line_no, "tile_y", args[1])?,
                speed_subpx: parse_speed_opt(line_no, args.get(2).copied())?,
            })
        }
        "face_actor" => {
            expect_argc(line_no, name, &args, 2)?;
            Ok(ScriptOp::FaceActor {
                actor_id: unquote(line_no, args[0])?,
                facing: parse_facing(line_no, args[1])?,
            })
        }
        "face_player" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::FacePlayer {
                facing: parse_facing(line_no, args[0])?,
            })
        }
        "set_actor_visible" => {
            expect_argc(line_no, name, &args, 2)?;
            Ok(ScriptOp::SetActorVisible {
                actor_id: unquote(line_no, args[0])?,
                visible: parse_bool(line_no, args[1])?,
            })
        }
        "camera_pan" => {
            expect_argc(line_no, name, &args, 3)?;
            Ok(ScriptOp::CameraPan {
                tile_x: parse_u16(line_no, "tile_x", args[0])?,
                tile_y: parse_u16(line_no, "tile_y", args[1])?,
                ticks: parse_u16(line_no, "ticks", args[2])?,
            })
        }
        "camera_reset" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::CameraReset {
                ticks: parse_u16(line_no, "ticks", args[0])?,
            })
        }
        "fade_screen" => {
            if args.len() != 2 && args.len() != 5 {
                return Err(ScriptError::Syntax {
                    line: line_no,
                    message: format!(
                        "`fade_screen` expects 2 or 5 argument(s), got {}",
                        args.len()
                    ),
                });
            }
            let alpha_pct = parse_u8(line_no, "fade alpha percentage", args[0])?;
            if alpha_pct > 100 {
                return Err(ScriptError::Syntax {
                    line: line_no,
                    message: format!("fade alpha percentage `{alpha_pct}` exceeds 100"),
                });
            }
            let ticks = parse_u16(line_no, "ticks", args[1])?;
            let color = if args.len() == 5 {
                [
                    parse_u8(line_no, "fade red channel", args[2])?,
                    parse_u8(line_no, "fade green channel", args[3])?,
                    parse_u8(line_no, "fade blue channel", args[4])?,
                ]
            } else {
                [0, 0, 0]
            };
            Ok(ScriptOp::FadeScreen {
                alpha_pct,
                ticks,
                color,
            })
        }
        "screen_shake" => {
            expect_argc(line_no, name, &args, 2)?;
            Ok(ScriptOp::ScreenShake {
                intensity_px: parse_u8(line_no, "shake intensity_px", args[0])?,
                ticks: parse_u16(line_no, "ticks", args[1])?,
            })
        }
        "portal_effect" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::PortalEffect {
                ticks: parse_u16(line_no, "ticks", args[0])?,
            })
        }
        "add_party" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::AddParty {
                character_id: unquote(line_no, args[0])?,
            })
        }
        "remove_party" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::RemoveParty {
                character_id: unquote(line_no, args[0])?,
            })
        }
        "set_party_leader" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::SetPartyLeader {
                character_id: unquote(line_no, args[0])?,
            })
        }
        "heal_party" => {
            expect_argc(line_no, name, &args, 0)?;
            Ok(ScriptOp::HealParty)
        }
        "set_era" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::SetEra {
                era_id: unquote(line_no, args[0])?,
            })
        }
        "travel_era" => {
            expect_argc_range(line_no, name, &args, 1, 2)?;
            let era_id = unquote(line_no, args[0])?;
            let spawn_id = match args.get(1) {
                Some(&tok) => Some(unquote(line_no, tok)?),
                None => None,
            };
            Ok(ScriptOp::TravelEra { era_id, spawn_id })
        }
        "start_battle" => {
            expect_argc_range(line_no, name, &args, 2, 5)?;
            let encounter_id = unquote(line_no, args[0])?;
            let mut enemies = Vec::with_capacity(args.len() - 1);
            for arg in &args[1..] {
                enemies.push(unquote(line_no, arg)?);
            }
            Ok(ScriptOp::StartBattle {
                encounter_id,
                enemies,
            })
        }
        "start_minigame" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::StartMinigame {
                minigame_id: unquote(line_no, args[0])?,
            })
        }
        "open_shop" => {
            expect_argc(line_no, name, &args, 1)?;
            Ok(ScriptOp::OpenShop {
                shop_id: unquote(line_no, args[0])?,
            })
        }
        "board_vehicle" => {
            expect_argc(line_no, name, &args, 0)?;
            Ok(ScriptOp::BoardVehicle)
        }
        "trigger_ending" => {
            expect_argc_range(line_no, name, &args, 0, 1)?;
            let ending_id = match args.first() {
                Some(&tok) => Some(unquote(line_no, tok)?),
                None => None,
            };
            Ok(ScriptOp::TriggerEnding { ending_id })
        }
        other => Err(ScriptError::Syntax {
            line: line_no,
            message: format!("unknown script command `{other}`"),
        }),
    }
}

fn expect_argc(
    line_no: usize,
    name: &str,
    args: &[&str],
    expected: usize,
) -> Result<(), ScriptError> {
    if args.len() != expected {
        return Err(ScriptError::Syntax {
            line: line_no,
            message: format!(
                "`{name}` expects {expected} argument(s), got {}",
                args.len()
            ),
        });
    }
    Ok(())
}

fn expect_argc_range(
    line_no: usize,
    name: &str,
    args: &[&str],
    min: usize,
    max: usize,
) -> Result<(), ScriptError> {
    if !(min..=max).contains(&args.len()) {
        return Err(ScriptError::Syntax {
            line: line_no,
            message: format!(
                "`{name}` expects {min}..={max} argument(s), got {}",
                args.len()
            ),
        });
    }
    Ok(())
}

fn parse_u8(line_no: usize, label: &str, token: &str) -> Result<u8, ScriptError> {
    token.parse::<u8>().map_err(|_| ScriptError::Syntax {
        line: line_no,
        message: format!("invalid {label} `{token}`"),
    })
}

fn parse_u16(line_no: usize, label: &str, token: &str) -> Result<u16, ScriptError> {
    token.parse::<u16>().map_err(|_| ScriptError::Syntax {
        line: line_no,
        message: format!("invalid {label} `{token}`"),
    })
}

fn parse_u32(line_no: usize, label: &str, token: &str) -> Result<u32, ScriptError> {
    token.parse::<u32>().map_err(|_| ScriptError::Syntax {
        line: line_no,
        message: format!("invalid {label} `{token}`"),
    })
}

fn parse_bool(line_no: usize, token: &str) -> Result<bool, ScriptError> {
    match token {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(ScriptError::Syntax {
            line: line_no,
            message: format!("expected boolean `true`/`false`, got `{other}`"),
        }),
    }
}

fn parse_facing(line_no: usize, token: &str) -> Result<String, ScriptError> {
    let dir = unquote(line_no, token)?;
    if matches!(dir.as_str(), "up" | "down" | "left" | "right") {
        Ok(dir)
    } else {
        Err(ScriptError::Syntax {
            line: line_no,
            message: format!("expected facing `up`/`down`/`left`/`right`, got `{dir}`"),
        })
    }
}

fn parse_speed_opt(line_no: usize, token: Option<&str>) -> Result<u16, ScriptError> {
    let Some(tok) = token else {
        return Ok(DEFAULT_MOVE_SPEED_SUBPX);
    };
    let speed = parse_u16(line_no, "speed_subpx", tok)?;
    if speed == 0 {
        return Err(ScriptError::Syntax {
            line: line_no,
            message: "movement speed_subpx must be non-zero".to_string(),
        });
    }
    Ok(speed)
}

fn parse_call(line_no: usize, expr: &str) -> Result<(&str, Vec<&str>), ScriptError> {
    let open = expr.find('(').ok_or_else(|| ScriptError::Syntax {
        line: line_no,
        message: format!("expected call expression `name(...)`, got `{expr}`"),
    })?;
    if !expr.ends_with(')') {
        return Err(ScriptError::Syntax {
            line: line_no,
            message: format!("expected closing `)` in `{expr}`"),
        });
    }
    let name = expr[..open].trim();
    let inner = expr[open + 1..expr.len() - 1].trim();
    if inner.is_empty() {
        return Ok((name, Vec::new()));
    }
    let args = split_args(inner);
    Ok((name, args))
}

fn split_args(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quotes = false;
    let mut start = 0;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                parts.push(inner[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(inner[start..].trim());
    parts
}

fn unquote(line_no: usize, token: &str) -> Result<String, ScriptError> {
    if token.len() >= 2 && token.starts_with('"') && token.ends_with('"') {
        Ok(token[1..token.len() - 1].to_string())
    } else {
        Err(ScriptError::Syntax {
            line: line_no,
            message: format!("expected quoted string, got `{token}`"),
        })
    }
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

#[cfg(test)]
mod tests {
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
        let empty_err =
            ScriptProgram::parse(empty_option_label).expect_err("empty label must fail");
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
}
