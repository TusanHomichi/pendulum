use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kit_diag::{FileId, JsonNode, Origin, SourceFile, Span};
use kit_pack::error::Seg;
use kit_pack::key::Key;
use kit_pack::manifest::GameExt;
use kit_pack::provenance::Ledger;
use pendulum_schema::PendulumExt;

use crate::diagnostics::Diagnostic;
use crate::vfs::ContentStack;

/// One structured step inside a parsed JSON document.
#[derive(Clone, Copy)]
pub(super) enum JsonStep<'a> {
    Field(&'a str),
    Index(usize),
}

/// Which token span of the resolved JSON step to highlight.
#[derive(Clone, Copy)]
pub(super) enum SpanTarget {
    /// The quoted object key token (e.g. `"id"`, `"wind_hazard"`).
    Key,
    /// The value token (e.g. `"missing_room"`, `"item.absent"`, array item).
    Value,
}

/// One candidate field/path that can be responsible for a validation diagnostic.
#[derive(Clone, Copy)]
pub(super) struct AttrCandidate<'a> {
    /// Field path below the document root (for family docs) or record key (for
    /// table docs) to query in `kit-pack`'s provenance ledger.
    pub(super) ledger_fields: &'a [&'a str],
    /// When true, consider writes below `ledger_fields` too (`last_writer_within`),
    /// for whole-struct or whole-record checks.
    pub(super) include_descendants: bool,
    /// Structured JSON steps to locate the token inside the attributed file.
    pub(super) json_steps: &'a [JsonStep<'a>],
    /// Whether the final step highlights its object key or its value token.
    pub(super) span_target: SpanTarget,
}

impl<'a> AttrCandidate<'a> {
    /// Exact/ancestor ledger attribution for one top-level field, highlighting its key.
    pub(super) const fn field_key(field: &'a [&'a str; 1], steps: &'a [JsonStep<'a>]) -> Self {
        Self {
            ledger_fields: field,
            include_descendants: false,
            json_steps: steps,
            span_target: SpanTarget::Key,
        }
    }

    /// Exact/ancestor ledger attribution for one top-level field, highlighting its value.
    pub(super) const fn field_value(field: &'a [&'a str; 1], steps: &'a [JsonStep<'a>]) -> Self {
        Self {
            ledger_fields: field,
            include_descendants: false,
            json_steps: steps,
            span_target: SpanTarget::Value,
        }
    }

    /// Subtree ledger attribution (`last_writer_within`) for a composite field,
    /// highlighting its key.
    pub(super) const fn subtree_key(field: &'a [&'a str; 1], steps: &'a [JsonStep<'a>]) -> Self {
        Self {
            ledger_fields: field,
            include_descendants: true,
            json_steps: steps,
            span_target: SpanTarget::Key,
        }
    }
}

/// Lazy, cached, structured diagnostic locator backed by `ContentStack`'s
/// mount-time `SourceMap` and `kit-pack`'s provenance `Ledger`.
///
/// Clean validations perform zero JSON reparses and zero filesystem reads.
/// When a diagnostic is emitted, each attributed `FileId` is parsed at most
/// once with `kit_diag::parse` (preserving full `kit_diag::MAX_DEPTH` = 128).
pub(super) struct SourceLocator<'s> {
    stack: &'s ContentStack,
    parsed: RefCell<BTreeMap<FileId, Option<JsonNode>>>,
}

impl<'s> SourceLocator<'s> {
    pub(super) fn new(stack: &'s ContentStack) -> Self {
        Self {
            stack,
            parsed: RefCell::new(BTreeMap::new()),
        }
    }

    /// Campaign entry points live inside this game's manifest extension.
    pub(super) fn diag_entry(
        &self,
        file_id: FileId,
        code: &str,
        message: String,
        field: &str,
        suggestion: Option<String>,
    ) -> Diagnostic {
        let steps = [
            JsonStep::Field("game"),
            JsonStep::Field(PendulumExt::NAMESPACE),
            JsonStep::Field(field),
        ];
        let Some(input) = self.stack.sources().file(file_id) else {
            return finish_diag(Diagnostic::error(code, message), suggestion);
        };
        let origin = self.with_parsed(file_id, |root| {
            let (origin, _) = walk_steps(root, root.origin, &steps, SpanTarget::Key);
            origin
        });
        build_diag(code, message, input, origin.map(|o| o.span), suggestion)
    }

    /// File path of the layer that last wrote `field` on family document `doc`.
    pub(super) fn document_field_file(&self, doc: &str, field: &str) -> Option<PathBuf> {
        let step = [JsonStep::Field(field)];
        let fields = [field];
        let cand = [AttrCandidate::field_key(&fields, &step)];
        let file_id = if let Some(ledger) = self.stack.content().ledger() {
            let mut prefix = vec![Seg::Doc(doc.to_owned())];
            let (layer, _) = pick_layer_and_candidate(ledger, &mut prefix, &cand);
            self.layer_files(doc, layer)
                .next()
                .or_else(|| self.stack.content().document_sources(doc).next())?
        } else {
            self.resolve_document(doc, &cand)?.0
        };
        let input = self.stack.sources().file(file_id)?;
        Some(source_file_path(input))
    }

    /// Emits a located diagnostic for a family document (`maps/*`, `palettes/*`, `sprites/*`).
    pub(super) fn diag_document(
        &self,
        doc: &str,
        code: &str,
        message: String,
        candidates: &[AttrCandidate<'_>],
        suggestion: Option<String>,
    ) -> Diagnostic {
        let Some((file_id, span)) = self.resolve_document(doc, candidates) else {
            return finish_diag(Diagnostic::error(code, message), suggestion);
        };
        let Some(input) = self.stack.sources().file(file_id) else {
            return finish_diag(Diagnostic::error(code, message), suggestion);
        };
        build_diag(code, message, input, span, suggestion)
    }

    /// Emits a located diagnostic for a record inside a record table (`shops`,
    /// `characters`, `enemy_ai`, `dialogue`, ...).
    pub(super) fn diag_record(
        &self,
        doc: &str,
        record_id: &str,
        code: &str,
        message: String,
        candidates: &[AttrCandidate<'_>],
        suggestion: Option<String>,
    ) -> Diagnostic {
        let Some((file_id, span)) = self.resolve_record(doc, record_id, candidates) else {
            return finish_diag(Diagnostic::error(code, message), suggestion);
        };
        let Some(input) = self.stack.sources().file(file_id) else {
            return finish_diag(Diagnostic::error(code, message), suggestion);
        };
        build_diag(code, message, input, span, suggestion)
    }

    fn resolve_document(
        &self,
        doc: &str,
        candidates: &[AttrCandidate<'_>],
    ) -> Option<(FileId, Option<Span>)> {
        let primary = candidates.first()?;
        if let Some(ledger) = self.stack.content().ledger() {
            let mut prefix = vec![Seg::Doc(doc.to_owned())];
            let (layer, chosen) = pick_layer_and_candidate(ledger, &mut prefix, candidates);
            let file_id = self
                .layer_files(doc, layer)
                .next()
                .or_else(|| self.stack.content().document_sources(doc).next())?;
            let span = self.with_parsed(file_id, |root| {
                let (origin, _) =
                    walk_steps(root, root.origin, chosen.json_steps, chosen.span_target);
                origin.span
            });
            return Some((file_id, span));
        }

        // Fallback when provenance is off: scan mounted document inputs newest-first
        // for the latest file that structurally defines the target path.
        let mut fallback: Option<(FileId, Option<Span>)> = None;
        for file_id in self.stack.content().document_sources(doc).rev() {
            if let Some(span) = self
                .with_parsed(file_id, |root| {
                    let (origin, matched) =
                        walk_steps(root, root.origin, primary.json_steps, primary.span_target);
                    (matched > 0).then_some(origin.span)
                })
                .flatten()
            {
                return Some((file_id, Some(span)));
            }
            if fallback.is_none() {
                let span = self.with_parsed(file_id, |root| root.origin.span);
                fallback = Some((file_id, span));
            }
        }
        fallback
    }

    fn resolve_record(
        &self,
        doc: &str,
        record_id: &str,
        candidates: &[AttrCandidate<'_>],
    ) -> Option<(FileId, Option<Span>)> {
        let primary = candidates.first()?;
        if let Some(ledger) = self.stack.content().ledger() {
            let mut prefix = vec![Seg::Doc(doc.to_owned()), Seg::Key(Key::str(record_id))];
            let (layer, chosen) = pick_layer_and_candidate(ledger, &mut prefix, candidates);
            let mut first_in_layer: Option<FileId> = None;
            for file_id in self.layer_files(doc, layer) {
                if first_in_layer.is_none() {
                    first_in_layer = Some(file_id);
                }
                if let Some(span) = self
                    .with_parsed(file_id, |root| {
                        locate_in_table(root, record_id, chosen.json_steps, chosen.span_target)
                            .map(|(origin, _)| origin.span)
                    })
                    .flatten()
                {
                    return Some((file_id, Some(span)));
                }
            }
            if let Some(file_id) = first_in_layer {
                let span = self.with_parsed(file_id, |root| root.origin.span);
                return Some((file_id, span));
            }
        }

        // Fallback when provenance is off (or layer had no parsed match):
        // scan mounted inputs newest-first for a structured table entry.
        let mut record_only: Option<(FileId, Option<Span>)> = None;
        for file_id in self.stack.content().document_sources(doc).rev() {
            if let Some((origin, matched)) = self
                .with_parsed(file_id, |root| {
                    locate_in_table(root, record_id, primary.json_steps, primary.span_target)
                })
                .flatten()
            {
                if primary.json_steps.is_empty() || matched > 0 {
                    return Some((file_id, Some(origin.span)));
                }
                if record_only.is_none() {
                    record_only = Some((file_id, Some(origin.span)));
                }
            }
        }
        record_only
    }

    /// Mounted `FileId`s of `doc` belonging to load-order `layer` (`0` = root,
    /// `1+` = overlays), in member order.
    fn layer_files<'a>(
        &'a self,
        doc: &str,
        layer: usize,
    ) -> impl Iterator<Item = FileId> + use<'a, 's> {
        let label = self.stack.layer_source_label(layer);
        let is_root = layer == 0;
        self.stack
            .content()
            .document_sources(doc)
            .filter(move |&id| {
                let Some(expected) = label else {
                    return false;
                };
                let Some(input) = self.stack.sources().file(id) else {
                    return false;
                };
                input.source_label == expected && (is_root != input.path.starts_with("patches/"))
            })
    }

    /// Runs `f` on the cached structured parse of `file_id`, parsing at most
    /// once from `SourceMap` text via `kit_diag::parse`.
    fn with_parsed<R>(&self, file_id: FileId, f: impl FnOnce(&JsonNode) -> R) -> Option<R> {
        let mut cache = self.parsed.borrow_mut();
        let entry = cache.entry(file_id).or_insert_with(|| {
            let input = self.stack.sources().file(file_id)?;
            if input.text.is_empty() {
                return None;
            }
            kit_diag::parse(file_id, &input.text).ok()
        });
        entry.as_ref().map(f)
    }
}

/// Picks the winning load-order layer (`0` = root, `mod_ix + 1` = overlay) and
/// candidate from `ledger`.
fn pick_layer_and_candidate<'a>(
    ledger: &Ledger,
    prefix: &mut Vec<Seg>,
    candidates: &'a [AttrCandidate<'a>],
) -> (usize, &'a AttrCandidate<'a>) {
    let base_len = prefix.len();
    let mut best: Option<(u32, u64, &'a AttrCandidate<'a>)> = None;

    for cand in candidates {
        prefix.truncate(base_len);
        prefix.extend(
            cand.ledger_fields
                .iter()
                .map(|f| Seg::Field((*f).to_owned())),
        );
        if cand.include_descendants {
            if let Some(mod_ix) = ledger.last_writer_within(prefix) {
                return (mod_ix as usize + 1, cand);
            }
            continue;
        }
        if let Some((mod_ix, seq)) = latest_write_at_or_above(ledger, prefix)
            && best.is_none_or(|(_, best_seq, _)| seq > best_seq)
        {
            best = Some((mod_ix, seq, cand));
        }
    }
    prefix.truncate(base_len);

    match best {
        Some((mod_ix, _, cand)) => (mod_ix as usize + 1, cand),
        None => (0, &candidates[0]),
    }
}

/// Latest recorded write at `path` or any ancestor prefix of `path`, returning
/// `(mod_ix, seq)`. Mirrors [`Ledger::last_writer`] while exposing `seq` so
/// cross-field invariants can attribute blame to the most recently written
/// participating field.
fn latest_write_at_or_above(ledger: &Ledger, path: &[Seg]) -> Option<(u32, u64)> {
    (0..=path.len())
        .flat_map(|n| ledger.writes_at(&path[..n]))
        .max_by_key(|r| r.seq)
        .map(|r| (r.mod_ix, r.seq))
}

/// Locates `record_id` inside a parsed table file or patch (handling direct
/// edits, `$add`, table-root `$replace`, and nested `$replace`), then walks
/// `steps` inside that record. Returns `None` when this file does not write
/// `record_id`.
fn locate_in_table(
    root: &JsonNode,
    record_id: &str,
    steps: &[JsonStep<'_>],
    target: SpanTarget,
) -> Option<(Origin, usize)> {
    let table_root = root.get("$replace").unwrap_or(root);
    let member = table_root
        .member(record_id)
        .or_else(|| table_root.get("$add").and_then(|add| add.member(record_id)))?;
    Some(walk_steps(&member.value, member.key_origin, steps, target))
}

/// Walks structured `steps` through `cur`, unwrapping `$replace` wrappers at
/// every step, returning the deepest matched token origin and matched depth.
fn walk_steps(
    mut cur: &JsonNode,
    mut best_origin: Origin,
    steps: &[JsonStep<'_>],
    target: SpanTarget,
) -> (Origin, usize) {
    let mut matched = 0usize;
    for (idx, step) in steps.iter().enumerate() {
        let is_last = idx + 1 == steps.len();
        match *step {
            JsonStep::Field(name) => {
                let obj = cur.get("$replace").unwrap_or(cur);
                let Some(member) = obj.member(name) else {
                    break;
                };
                matched += 1;
                best_origin = if is_last {
                    match target {
                        SpanTarget::Key => member.key_origin,
                        SpanTarget::Value => member.value.origin,
                    }
                } else {
                    member.key_origin
                };
                cur = &member.value;
            }
            JsonStep::Index(i) => {
                let arr = cur.get("$replace").unwrap_or(cur);
                let Some(elem) = arr.as_array().and_then(|items| items.get(i)) else {
                    break;
                };
                matched += 1;
                best_origin = elem.origin;
                cur = elem;
            }
        }
    }
    (best_origin, matched)
}

fn source_file_path(input: &SourceFile) -> PathBuf {
    Path::new(&input.source_label).join(&input.path)
}

fn build_diag(
    code: &str,
    message: String,
    input: &SourceFile,
    span: Option<Span>,
    suggestion: Option<String>,
) -> Diagnostic {
    let mut diag = Diagnostic::error(code, message).with_file(source_file_path(input));
    if let Some(span) = span
        && !input.text.is_empty()
    {
        let (line, col, len, src) = span_to_location(&input.text, span);
        diag = diag.with_location(line, col, len, src);
    }
    finish_diag(diag, suggestion)
}

fn finish_diag(mut diag: Diagnostic, suggestion: Option<String>) -> Diagnostic {
    if let Some(help) = suggestion {
        diag = diag.with_suggestion(help);
    }
    diag
}

fn span_to_location(text: &str, span: Span) -> (usize, usize, usize, Option<String>) {
    let start = text.floor_char_boundary(span.start.min(text.len()));
    let end = text.floor_char_boundary(span.end.min(text.len()).max(start));
    let (line, col) = kit_diag::line_col(text, start);
    let source_line = text.lines().nth(line - 1).map(str::to_owned);
    let first_line = text[start..end].split('\n').next().unwrap_or("");
    let first_line = first_line.strip_suffix('\r').unwrap_or(first_line);
    let span_len = first_line.chars().count().max(1);
    (line, col, span_len, source_line)
}
