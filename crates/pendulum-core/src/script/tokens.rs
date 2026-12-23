//! Token, numeric literal, call-argument, and source-span helpers for `.script` parsing.

use crate::diagnostics::suggest_closest;

use super::ScriptSpan;
use super::parser::{ParserCtx, SourceLine};
use super::stmt::{DEFAULT_MOVE_SPEED_SUBPX, KNOWN_COMMANDS, KNOWN_FACINGS};

pub(super) fn expect_argc_range(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    name: &str,
    args: &[&str],
    min: usize,
    max: usize,
) -> Option<()> {
    if !(min..=max).contains(&args.len()) {
        ctx.push_error(
            "script.syntax",
            slice_span(line, line.code),
            line.raw,
            format!(
                "`{name}` expects {min}..={max} argument(s), got {}",
                args.len()
            ),
            None,
        );
        return None;
    }
    Some(())
}

pub(super) fn parse_u8(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    label: &str,
    token: &str,
) -> Option<u8> {
    token.parse::<u8>().ok().or_else(|| {
        ctx.push_error(
            "script.syntax",
            slice_span(line, token),
            line.raw,
            format!("invalid {label} `{token}`"),
            None,
        );
        None
    })
}

pub(super) fn parse_u16(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    label: &str,
    token: &str,
) -> Option<u16> {
    token.parse::<u16>().ok().or_else(|| {
        ctx.push_error(
            "script.syntax",
            slice_span(line, token),
            line.raw,
            format!("invalid {label} `{token}`"),
            None,
        );
        None
    })
}

pub(super) fn parse_u32(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    label: &str,
    token: &str,
) -> Option<u32> {
    token.parse::<u32>().ok().or_else(|| {
        ctx.push_error(
            "script.syntax",
            slice_span(line, token),
            line.raw,
            format!("invalid {label} `{token}`"),
            None,
        );
        None
    })
}

pub(super) fn parse_bool(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    token: &str,
) -> Option<bool> {
    match token {
        "true" => Some(true),
        "false" => Some(false),
        other => {
            ctx.push_error(
                "script.syntax",
                slice_span(line, token),
                line.raw,
                format!("expected boolean `true`/`false`, got `{other}`"),
                Some("use unquoted `true` or `false`".to_string()),
            );
            None
        }
    }
}

pub(super) fn parse_facing(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    token: &str,
) -> Option<String> {
    let dir = unquote(ctx, line, token)?;
    if matches!(dir.as_str(), "up" | "down" | "left" | "right") {
        Some(dir)
    } else {
        let suggestion = suggest_closest(&dir, KNOWN_FACINGS.iter().copied())
            .map(|m| format!("did you mean `{m}`?"));
        ctx.push_error(
            "script.syntax",
            slice_span(line, token),
            line.raw,
            format!("expected facing `up`/`down`/`left`/`right`, got `{dir}`"),
            suggestion,
        );
        None
    }
}

pub(super) fn parse_speed_opt(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    token: Option<&str>,
) -> Option<u16> {
    let Some(tok) = token else {
        return Some(DEFAULT_MOVE_SPEED_SUBPX);
    };
    let speed = parse_u16(ctx, line, "speed_subpx", tok)?;
    if speed == 0 {
        ctx.push_error(
            "script.syntax",
            slice_span(line, tok),
            line.raw,
            "movement speed_subpx must be non-zero",
            Some("use a positive integer such as `24`".to_string()),
        );
        return None;
    }
    Some(speed)
}

pub(super) fn parse_call<'a>(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    expr: &'a str,
) -> Option<(&'a str, Vec<&'a str>)> {
    let Some(open) = expr.find('(') else {
        let first_word = expr.split_whitespace().next().unwrap_or(expr);
        let suggestion = suggest_closest(first_word, KNOWN_COMMANDS.iter().copied())
            .map(|m| format!("did you mean `{m}(...)`?"));
        ctx.push_error(
            "script.syntax",
            slice_span(line, expr),
            line.raw,
            format!("expected call expression `name(...)`, got `{expr}`"),
            suggestion,
        );
        return None;
    };
    if !expr.ends_with(')') {
        ctx.push_error(
            "script.syntax",
            eol_span(line),
            line.raw,
            format!("expected closing `)` in `{expr}`"),
            None,
        );
        return None;
    }
    let name = expr[..open].trim();
    let inner = expr[open + 1..expr.len() - 1].trim();
    if inner.is_empty() {
        return Some((name, Vec::new()));
    }
    Some((name, split_args(inner)))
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

pub(super) fn unquote(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    token: &str,
) -> Option<String> {
    if token.len() >= 2 && token.starts_with('"') && token.ends_with('"') {
        Some(token[1..token.len() - 1].to_string())
    } else {
        ctx.push_error(
            "script.syntax",
            slice_span(line, token),
            line.raw,
            format!("expected quoted string, got `{token}`"),
            Some(format!("wrap `{token}` in double quotes: `\"{token}\"`")),
        );
        None
    }
}

pub(super) fn slice_span(line: SourceLine<'_>, subslice: &str) -> ScriptSpan {
    let raw_start = line.raw.as_ptr() as usize;
    let raw_end = raw_start + line.raw.len();
    let sub_start = subslice.as_ptr() as usize;
    if sub_start >= raw_start && sub_start <= raw_end {
        let byte_off = sub_start - raw_start;
        if line.raw.is_char_boundary(byte_off) {
            return ScriptSpan {
                line: line.line_no,
                column: line.raw[..byte_off].chars().count() + 1,
                len: subslice.chars().count().max(1),
            };
        }
    }
    ScriptSpan {
        line: line.line_no,
        column: line.raw.chars().take_while(|c| c.is_whitespace()).count() + 1,
        len: line.code.chars().count().max(1),
    }
}

pub(super) fn eol_span(line: SourceLine<'_>) -> ScriptSpan {
    ScriptSpan {
        line: line.line_no,
        column: line.raw.chars().count().max(1),
        len: 1,
    }
}
