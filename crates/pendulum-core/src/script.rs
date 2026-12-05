use std::collections::BTreeMap;

use thiserror::Error;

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
    Wait {
        ticks: u16,
    },
    IfFlag {
        flag: String,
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
            let (fn_name, args) = parse_call(line_no, cond_header.trim())?;
            if fn_name != "flag" || args.len() != 1 {
                return Err(ScriptError::Syntax {
                    line: line_no,
                    message: "only `if flag(\"name\") {` conditions are supported".to_string(),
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
            let flag = unquote(line_no, args[0])?;
            let value = match args[1] {
                "true" => true,
                "false" => false,
                other => {
                    return Err(ScriptError::Syntax {
                        line: line_no,
                        message: format!("expected boolean `true`/`false`, got `{other}`"),
                    });
                }
            };
            Ok(ScriptOp::SetFlag { flag, value })
        }
        "give_item" => {
            expect_argc(line_no, name, &args, 2)?;
            let item_id = unquote(line_no, args[0])?;
            let count = args[1].parse::<u16>().map_err(|_| ScriptError::Syntax {
                line: line_no,
                message: format!("invalid item count `{}`", args[1]),
            })?;
            Ok(ScriptOp::GiveItem { item_id, count })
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
        "wait" => {
            expect_argc(line_no, name, &args, 1)?;
            let ticks = args[0].parse::<u16>().map_err(|_| ScriptError::Syntax {
                line: line_no,
                message: format!("invalid wait tick count `{}`", args[0]),
            })?;
            Ok(ScriptOp::Wait { ticks })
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
        assert!(matches!(ops[0], ScriptOp::IfFlag { .. }));
    }

    #[test]
    fn rejects_unclosed_blocks() {
        let src = r#"
            handler activate("npc") {
                say("hello")
        "#;
        assert!(ScriptProgram::parse(src).is_err());
    }
}
