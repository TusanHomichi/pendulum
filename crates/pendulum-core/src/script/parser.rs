use std::collections::BTreeMap;
use std::path::Path;

use crate::diagnostics::{Diagnostic, DiagnosticSeverity, suggest_closest};

use super::stmt::{
    eol_span, expect_argc, expect_argc_range, parse_call, parse_statement, parse_u16, parse_u32,
    slice_span, unquote,
};
use super::{
    ScriptChoiceOption, ScriptCondition, ScriptHandlerKind, ScriptOp, ScriptProgram, ScriptSpan,
    SpannedHandlerTarget, SpannedOpKind, SpannedScriptOp, VarCompareOp,
};

pub(crate) const KNOWN_CONDITIONS: &[&str] = &[
    "flag",
    "var",
    "var_cmp",
    "has_item",
    "in_party",
    "has_gold",
    "era",
    "actor_active",
    "actor_near",
    "input_held",
    "input_pressed",
];
pub(crate) const KNOWN_SCRIPT_INPUTS: &[&str] = &[
    "confirm", "cancel", "dash", "up", "down", "left", "right", "any",
];
const KNOWN_VAR_OPS: &[&str] = &["==", "!=", "<", ">", "<=", ">=", "&", "|"];

#[derive(Debug, Default)]
pub(crate) struct ParsedScriptOutput {
    pub(crate) program: Option<ScriptProgram>,
    pub(crate) spanned_handlers: BTreeMap<(ScriptHandlerKind, String), Vec<SpannedScriptOp>>,
    pub(crate) handler_targets: Vec<SpannedHandlerTarget>,
    pub(crate) diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Copy)]
pub(super) struct SourceLine<'a> {
    pub(super) line_no: usize,
    pub(super) raw: &'a str,
    pub(super) code: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Handler,
    If { allow_else: bool },
    Else,
    Option,
}

pub(super) struct ParserCtx<'a> {
    file: Option<&'a Path>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> ParserCtx<'a> {
    pub(super) fn push_error(
        &mut self,
        code: &str,
        span: ScriptSpan,
        raw_line: &str,
        message: impl Into<String>,
        suggestion: Option<String>,
    ) {
        let mut diag = Diagnostic::error(code, message).with_location(
            span.line,
            span.column,
            span.len,
            Some(raw_line.to_string()),
        );
        if let Some(path) = self.file {
            diag = diag.with_file(path);
        }
        if let Some(help) = suggestion {
            diag = diag.with_suggestion(help);
        }
        self.diagnostics.push(diag);
    }

    fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Error)
    }
}

pub fn parse_with_diagnostics(
    source: &str,
    file: Option<&Path>,
) -> (Option<ScriptProgram>, Vec<Diagnostic>) {
    let parsed = parse_spanned_with_diagnostics(source, file);
    (parsed.program, parsed.diagnostics)
}

pub(crate) fn parse_spanned_with_diagnostics(
    source: &str,
    file: Option<&Path>,
) -> ParsedScriptOutput {
    let lines: Vec<SourceLine<'_>> = source
        .lines()
        .enumerate()
        .filter_map(|(idx, raw)| {
            let uncommented = strip_comment(raw);
            let code = uncommented.trim();
            if code.is_empty() {
                None
            } else {
                Some(SourceLine {
                    line_no: idx + 1,
                    raw,
                    code,
                })
            }
        })
        .collect();

    let mut ctx = ParserCtx {
        file,
        diagnostics: Vec::new(),
    };
    let mut handlers: BTreeMap<(ScriptHandlerKind, String), Vec<ScriptOp>> = BTreeMap::new();
    let mut spanned_handlers: BTreeMap<(ScriptHandlerKind, String), Vec<SpannedScriptOp>> =
        BTreeMap::new();
    let mut handler_targets = Vec::new();
    let mut cursor = 0usize;

    while cursor < lines.len() {
        let line = lines[cursor];
        if line.code == "}" {
            ctx.push_error(
                "script.syntax",
                slice_span(line, line.code),
                line.raw,
                "unexpected `}` outside any handler block",
                None,
            );
            cursor += 1;
            continue;
        }

        let Some(rest) = strip_keyword_arg(line.code, "handler") else {
            let first_word = line
                .code
                .split(|c: char| c.is_whitespace() || c == '(' || c == '{')
                .next()
                .unwrap_or("");
            let help =
                suggest_closest(first_word, ["handler"]).map(|m| format!("did you mean `{m}`?"));
            ctx.push_error(
                "script.syntax",
                slice_span(
                    line,
                    if first_word.is_empty() {
                        line.code
                    } else {
                        first_word
                    },
                ),
                line.raw,
                format!(
                    "expected `handler <kind>(\"target\") {{`, got `{}`",
                    line.code
                ),
                help,
            );
            cursor += 1;
            if line.code.ends_with('{') {
                skip_braced_block(&lines, &mut cursor);
            }
            continue;
        };

        let rest = rest.trim();
        let (header, has_open_brace) = match rest.strip_suffix('{') {
            Some(h) => (h.trim(), true),
            None => {
                ctx.push_error(
                    "script.syntax",
                    eol_span(line),
                    line.raw,
                    "handler header must end with `{`",
                    Some("add `{` at the end of the handler declaration".to_string()),
                );
                (rest, false)
            }
        };

        let mut header_key = None;
        if let Some((kind_str, args)) = parse_call(&mut ctx, line, header) {
            if kind_str == "enter_row" {
                if expect_argc(&mut ctx, line, kind_str, &args, 2).is_some()
                    && let Some(target) = unquote(&mut ctx, line, args[0])
                    && let Some(row) = parse_u16(&mut ctx, line, "row", args[1])
                {
                    header_key = Some((ScriptHandlerKind::EnterRow(row), target));
                }
            } else if args.len() != 1 {
                ctx.push_error(
                    "script.syntax",
                    slice_span(line, header),
                    line.raw,
                    "handler expects exactly 1 string target argument",
                    None,
                );
            } else if let Some(target) = unquote(&mut ctx, line, args[0]) {
                let kind = match kind_str {
                    "new_game" => ScriptHandlerKind::NewGame,
                    "init" => ScriptHandlerKind::Init,
                    "activate" => ScriptHandlerKind::Activate,
                    "touch" => ScriptHandlerKind::Touch,
                    other => ScriptHandlerKind::Custom(other.to_string()),
                };
                header_key = Some((kind, target));
            }
            if let Some((kind, target)) = &header_key {
                handler_targets.push(SpannedHandlerTarget {
                    kind: kind.clone(),
                    target: target.clone(),
                    span: slice_span(line, args[0]),
                });
            }
        }

        cursor += 1;
        let (spanned_ops, closed_with_else) = parse_block(
            &mut ctx,
            &lines,
            &mut cursor,
            line,
            BlockKind::Handler,
            has_open_brace,
        );
        if closed_with_else {
            let err_line = lines[cursor - 1];
            ctx.push_error(
                "script.syntax",
                slice_span(err_line, err_line.code),
                err_line.raw,
                "unexpected `else` at handler block boundary",
                None,
            );
        }

        if let Some(key) = header_key {
            handlers.insert(key.clone(), spanned_to_ops(&spanned_ops));
            spanned_handlers.insert(key, spanned_ops);
        }
    }

    let program = (!ctx.has_errors()).then_some(ScriptProgram { handlers });
    ParsedScriptOutput {
        program,
        spanned_handlers,
        handler_targets,
        diagnostics: ctx.diagnostics,
    }
}

fn strip_keyword_arg<'a>(code: &'a str, kw: &str) -> Option<&'a str> {
    let rest = code.strip_prefix(kw)?;
    if rest.starts_with(char::is_whitespace) || rest.starts_with('(') {
        Some(rest)
    } else {
        None
    }
}

fn skip_braced_block(lines: &[SourceLine<'_>], cursor: &mut usize) {
    let mut depth = 1usize;
    while *cursor < lines.len() && depth > 0 {
        let code = lines[*cursor].code;
        if strip_keyword_arg(code, "handler").is_some() && depth == 1 {
            break;
        }
        let mut in_quotes = false;
        for ch in code.chars() {
            match ch {
                '"' => in_quotes = !in_quotes,
                '{' if !in_quotes => depth += 1,
                '}' if !in_quotes => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
        *cursor += 1;
    }
}

fn parse_block(
    ctx: &mut ParserCtx<'_>,
    lines: &[SourceLine<'_>],
    cursor: &mut usize,
    open_line: SourceLine<'_>,
    kind: BlockKind,
    require_closing: bool,
) -> (Vec<SpannedScriptOp>, bool) {
    let mut ops = Vec::new();
    while *cursor < lines.len() {
        let line = lines[*cursor];
        if line.code == "}" {
            *cursor += 1;
            return (ops, false);
        }
        if line.code == "} else {" {
            if matches!(kind, BlockKind::If { allow_else: true }) {
                *cursor += 1;
                return (ops, true);
            }
            ctx.push_error(
                "script.syntax",
                slice_span(line, line.code),
                line.raw,
                "unexpected `} else {` outside an `if` block",
                None,
            );
            *cursor += 1;
            continue;
        }
        if strip_keyword_arg(line.code, "handler").is_some() {
            if require_closing {
                let label = match kind {
                    BlockKind::Handler => "handler",
                    BlockKind::If { .. } => "`if`",
                    BlockKind::Else => "`else`",
                    BlockKind::Option => "`option`",
                };
                ctx.push_error(
                    "script.syntax",
                    slice_span(open_line, open_line.code),
                    open_line.raw,
                    format!(
                        "unclosed {label} block opened at line {} before next `handler`: expected `}}`",
                        open_line.line_no
                    ),
                    Some(format!("insert a closing `}}` before line {}", line.line_no)),
                );
            }
            return (ops, false);
        }

        if let Some(cond_rest) = strip_keyword_arg(line.code, "if") {
            let trimmed = cond_rest.trim();
            let (cond_header, has_open_brace) = match trimmed.strip_suffix('{') {
                Some(h) => (h.trim(), true),
                None => {
                    ctx.push_error(
                        "script.syntax",
                        eol_span(line),
                        line.raw,
                        "`if` statement must end with `{`",
                        None,
                    );
                    (trimmed, false)
                }
            };
            let (negated, call_expr) = match cond_header.strip_prefix("not") {
                Some(after) if after.starts_with(char::is_whitespace) => (true, after.trim()),
                _ => (false, cond_header),
            };
            let parsed_cond = parse_condition(ctx, line, call_expr);
            *cursor += 1;
            let (then_ops, has_else) = parse_block(
                ctx,
                lines,
                cursor,
                line,
                BlockKind::If { allow_else: true },
                has_open_brace,
            );
            let else_ops = if has_else {
                let else_line = lines[*cursor - 1];
                let (else_body, extra_else) =
                    parse_block(ctx, lines, cursor, else_line, BlockKind::Else, true);
                if extra_else {
                    ctx.push_error(
                        "script.syntax",
                        slice_span(line, line.code),
                        line.raw,
                        "duplicate `else` block",
                        None,
                    );
                }
                else_body
            } else {
                Vec::new()
            };
            if let Some((condition, arg_spans)) = parsed_cond {
                ops.push(SpannedScriptOp {
                    kind: SpannedOpKind::If {
                        condition,
                        negated,
                        then_ops,
                        else_ops,
                    },
                    span: slice_span(line, line.code),
                    arg_spans,
                });
            }
            continue;
        }

        if let Some(choice_rest) = line.code.strip_prefix("choice")
            && choice_rest.trim_start().starts_with('(')
        {
            let (header, has_open_brace) = match line.code.strip_suffix('{') {
                Some(h) => (h.trim(), true),
                None => {
                    ctx.push_error(
                        "script.syntax",
                        eol_span(line),
                        line.raw,
                        "`choice` block header must end with `{`",
                        None,
                    );
                    (line.code, false)
                }
            };
            let mut dialogue = None;
            let mut arg_spans = Vec::new();
            if let Some((fn_name, args)) = parse_call(ctx, line, header) {
                if fn_name != "choice" || args.len() != 1 {
                    ctx.push_error(
                        "script.syntax",
                        slice_span(line, header),
                        line.raw,
                        "`choice` expects exactly 1 dialogue_id string argument",
                        None,
                    );
                } else {
                    arg_spans.push(slice_span(line, args[0]));
                    dialogue = unquote(ctx, line, args[0]);
                }
            }
            *cursor += 1;
            let options = parse_choice_block(ctx, lines, cursor, line, has_open_brace);
            if let Some(dialogue_id) = dialogue {
                ops.push(SpannedScriptOp {
                    kind: SpannedOpKind::Choice {
                        dialogue_id,
                        options,
                    },
                    span: slice_span(line, line.code),
                    arg_spans,
                });
            }
            continue;
        }

        if let Some(op) = parse_statement(ctx, line) {
            ops.push(op);
        }
        *cursor += 1;
    }

    if require_closing {
        let block_name = match kind {
            BlockKind::Handler => "handler block",
            BlockKind::If { .. } => "`if` block",
            BlockKind::Else => "`else` block",
            BlockKind::Option => "`option` block",
        };
        ctx.push_error(
            "script.syntax",
            slice_span(open_line, open_line.code),
            open_line.raw,
            format!(
                "unclosed {block_name} opened at line {}: expected `}}`",
                open_line.line_no
            ),
            Some("add a matching `}` to close this block".to_string()),
        );
    }
    (ops, false)
}

fn parse_condition(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    call_expr: &str,
) -> Option<(ScriptCondition, Vec<ScriptSpan>)> {
    let (fn_name, args) = parse_call(ctx, line, call_expr)?;
    let arg_spans: Vec<ScriptSpan> = args.iter().map(|a| slice_span(line, a)).collect();
    let cond = match fn_name {
        "flag" => {
            expect_argc(ctx, line, fn_name, &args, 1)?;
            ScriptCondition::Flag(unquote(ctx, line, args[0])?)
        }
        "var" => {
            expect_argc(ctx, line, fn_name, &args, 3)?;
            let name = unquote(ctx, line, args[0])?;
            let op = parse_var_cmp_op(ctx, line, args[1])?;
            let value = parse_u16(ctx, line, "variable value", args[2])?;
            ScriptCondition::Var { name, op, value }
        }
        "var_cmp" => {
            expect_argc(ctx, line, fn_name, &args, 3)?;
            let lhs = unquote(ctx, line, args[0])?;
            let op = parse_var_cmp_op(ctx, line, args[1])?;
            let rhs = unquote(ctx, line, args[2])?;
            ScriptCondition::VarCmp { lhs, op, rhs }
        }
        "has_item" => {
            expect_argc_range(ctx, line, fn_name, &args, 1, 2)?;
            let item_id = unquote(ctx, line, args[0])?;
            let min_count = match args.get(1) {
                Some(&tok) => {
                    let count = parse_u16(ctx, line, "min_count", tok)?;
                    if count == 0 {
                        ctx.push_error(
                            "script.syntax",
                            slice_span(line, tok),
                            line.raw,
                            "`has_item` min_count must be >= 1",
                            None,
                        );
                        return None;
                    }
                    count
                }
                None => 1,
            };
            ScriptCondition::HasItem { item_id, min_count }
        }
        "in_party" => {
            expect_argc(ctx, line, fn_name, &args, 1)?;
            ScriptCondition::InParty(unquote(ctx, line, args[0])?)
        }
        "has_gold" => {
            expect_argc(ctx, line, fn_name, &args, 1)?;
            ScriptCondition::HasGold(parse_u32(ctx, line, "gold amount", args[0])?)
        }
        "era" => {
            expect_argc(ctx, line, fn_name, &args, 1)?;
            ScriptCondition::Era(unquote(ctx, line, args[0])?)
        }
        "actor_active" => {
            expect_argc(ctx, line, fn_name, &args, 1)?;
            ScriptCondition::ActorActive(unquote(ctx, line, args[0])?)
        }
        "actor_near" => {
            expect_argc(ctx, line, fn_name, &args, 1)?;
            ScriptCondition::ActorNear(unquote(ctx, line, args[0])?)
        }
        "input_held" | "input_pressed" => {
            expect_argc(ctx, line, fn_name, &args, 1)?;
            let btn = unquote(ctx, line, args[0])?;
            if !KNOWN_SCRIPT_INPUTS.contains(&btn.as_str()) {
                let suggestion = suggest_closest(&btn, KNOWN_SCRIPT_INPUTS.iter().copied())
                    .map(|m| format!("did you mean `\"{m}\"`?"));
                ctx.push_error(
                    "script.unknown_input",
                    slice_span(line, args[0]),
                    line.raw,
                    format!(
                        "unsupported input `{btn}` in `{fn_name}`; expected one of `confirm`, `cancel`, `dash`, `up`, `down`, `left`, `right`, or `any`"
                    ),
                    suggestion,
                );
                return None;
            }
            if fn_name == "input_held" {
                ScriptCondition::InputHeld(btn)
            } else {
                ScriptCondition::InputPressed(btn)
            }
        }
        _ => {
            let suggestion = suggest_closest(fn_name, KNOWN_CONDITIONS.iter().copied())
                .map(|m| format!("did you mean `{m}`?"));
            ctx.push_error(
                "script.syntax",
                slice_span(line, fn_name),
                line.raw,
                format!(
                    "unsupported `if` condition `{fn_name}`; expected `flag`, `var`, `var_cmp`, `has_item`, `in_party`, `has_gold`, `era`, `actor_active`, `actor_near`, `input_held`, or `input_pressed`"
                ),
                suggestion,
            );
            return None;
        }
    };
    Some((cond, arg_spans))
}

fn parse_var_cmp_op(
    ctx: &mut ParserCtx<'_>,
    line: SourceLine<'_>,
    token: &str,
) -> Option<VarCompareOp> {
    let raw = unquote(ctx, line, token)?;
    VarCompareOp::from_symbol(&raw).or_else(|| {
        let suggestion = suggest_closest(&raw, KNOWN_VAR_OPS.iter().copied())
            .map(|m| format!("did you mean `\"{m}\"`?"));
        ctx.push_error(
            "script.syntax",
            slice_span(line, token),
            line.raw,
            format!(
                "unsupported comparison operator `{raw}`; expected one of `==`, `!=`, `<`, `>`, `<=`, `>=`, `&`, `|`"
            ),
            suggestion,
        );
        None
    })
}

fn parse_choice_block(
    ctx: &mut ParserCtx<'_>,
    lines: &[SourceLine<'_>],
    cursor: &mut usize,
    choice_line: SourceLine<'_>,
    require_closing: bool,
) -> Vec<(String, Vec<SpannedScriptOp>)> {
    let mut options = Vec::new();
    while *cursor < lines.len() {
        let line = lines[*cursor];
        if line.code == "}" {
            *cursor += 1;
            if !(2..=8).contains(&options.len()) {
                ctx.push_error(
                    "script.syntax",
                    slice_span(choice_line, choice_line.code),
                    choice_line.raw,
                    format!(
                        "`choice` block requires 2..=8 `option(...)` branches, got {}",
                        options.len()
                    ),
                    None,
                );
            }
            return options;
        }
        if line.code == "} else {" {
            ctx.push_error(
                "script.syntax",
                slice_span(line, line.code),
                line.raw,
                "unexpected `} else {` inside `choice` block",
                None,
            );
            *cursor += 1;
            continue;
        }
        if strip_keyword_arg(line.code, "handler").is_some() {
            if require_closing {
                ctx.push_error(
                    "script.syntax",
                    slice_span(choice_line, choice_line.code),
                    choice_line.raw,
                    format!(
                        "unclosed `choice` block opened at line {}: expected `}}`",
                        choice_line.line_no
                    ),
                    Some(format!("insert `}}` before line {}", line.line_no)),
                );
            }
            return options;
        }

        let (header, has_open_brace) = match line.code.strip_suffix('{') {
            Some(h) => (h.trim(), true),
            None => {
                ctx.push_error(
                    "script.syntax",
                    slice_span(line, line.code),
                    line.raw,
                    format!(
                        "expected `option(\"label\") {{` inside `choice` block, got `{}`",
                        line.code
                    ),
                    None,
                );
                *cursor += 1;
                continue;
            }
        };

        let mut option_label = None;
        if let Some((fn_name, args)) = parse_call(ctx, line, header) {
            if fn_name != "option" || args.len() != 1 {
                let suggestion =
                    suggest_closest(fn_name, ["option"]).map(|m| format!("did you mean `{m}`?"));
                ctx.push_error(
                    "script.syntax",
                    slice_span(line, header),
                    line.raw,
                    "expected `option(\"label\") {` inside `choice` block",
                    suggestion,
                );
            } else if let Some(label) = unquote(ctx, line, args[0]) {
                if label.trim().is_empty() {
                    ctx.push_error(
                        "script.syntax",
                        slice_span(line, args[0]),
                        line.raw,
                        "`option` label must not be empty",
                        None,
                    );
                } else {
                    option_label = Some(label);
                }
            }
        }

        *cursor += 1;
        let (ops, closed_with_else) =
            parse_block(ctx, lines, cursor, line, BlockKind::Option, has_open_brace);
        if closed_with_else {
            let err_line = lines[*cursor - 1];
            ctx.push_error(
                "script.syntax",
                slice_span(err_line, err_line.code),
                err_line.raw,
                "unexpected `else` at `option` block boundary",
                None,
            );
        }
        if let Some(label) = option_label {
            options.push((label, ops));
        }
    }

    if require_closing {
        ctx.push_error(
            "script.syntax",
            slice_span(choice_line, choice_line.code),
            choice_line.raw,
            format!(
                "unclosed `choice` block opened at line {}: expected `}}`",
                choice_line.line_no
            ),
            Some("add a matching `}` to close this `choice` block".to_string()),
        );
    }
    options
}

fn spanned_to_ops(spanned: &[SpannedScriptOp]) -> Vec<ScriptOp> {
    spanned
        .iter()
        .map(|s| match &s.kind {
            SpannedOpKind::Leaf(op) => op.clone(),
            SpannedOpKind::Choice {
                dialogue_id,
                options,
            } => ScriptOp::Choice {
                dialogue_id: dialogue_id.clone(),
                options: options
                    .iter()
                    .map(|(label, branch)| ScriptChoiceOption {
                        label: label.clone(),
                        ops: spanned_to_ops(branch),
                    })
                    .collect(),
            },
            SpannedOpKind::If {
                condition,
                negated,
                then_ops,
                else_ops,
            } => ScriptOp::If {
                condition: condition.clone(),
                negated: *negated,
                then_ops: spanned_to_ops(then_ops),
                else_ops: spanned_to_ops(else_ops),
            },
        })
        .collect()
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
