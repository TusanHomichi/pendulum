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

/// Deterministic VM instruction compiled from a human-readable `.script` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptOp {
    Say {
        dialogue_id: String,
    },
    SetFlag {
        flag: String,
        value: bool,
    },
    GiveItem {
        item_id: String,
        count: u16,
    },
    Warp {
        map_id: String,
        spawn_id: String,
    },
    PlayMusic {
        track_id: String,
    },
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
    StartBattle {
        encounter_id: String,
        enemies: Vec<String>,
    },
    OpenShop {
        shop_id: String,
    },
    BoardVehicle,
    IfFlag {
        flag: String,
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
            let (fn_name, args) = parse_call(line_no, call_expr)?;
            if fn_name != "flag" || args.len() != 1 {
                return Err(ScriptError::Syntax {
                    line: line_no,
                    message: "only `if flag(\"name\") {` and `if not flag(\"name\") {` conditions are supported"
                        .to_string(),
                });
            }
            let flag = unquote(line_no, args[0])?;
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
            ops.push(ScriptOp::IfFlag {
                flag,
                negated,
                then_ops,
                else_ops,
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
            expect_argc(line_no, name, &args, 2)?;
            let alpha_pct = args[0].parse::<u8>().map_err(|_| ScriptError::Syntax {
                line: line_no,
                message: format!("invalid alpha percentage `{}`", args[0]),
            })?;
            if alpha_pct > 100 {
                return Err(ScriptError::Syntax {
                    line: line_no,
                    message: format!("fade alpha percentage `{alpha_pct}` exceeds 100"),
                });
            }
            Ok(ScriptOp::FadeScreen {
                alpha_pct,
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

fn parse_u16(line_no: usize, label: &str, token: &str) -> Result<u16, ScriptError> {
    token.parse::<u16>().map_err(|_| ScriptError::Syntax {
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
        assert!(matches!(ops[0], ScriptOp::IfFlag { negated: false, .. }));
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
        assert!(matches!(touch[0], ScriptOp::IfFlag { negated: true, .. }));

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
                    ticks: 15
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
    }
}
