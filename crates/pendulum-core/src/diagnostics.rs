use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Serialize, Serializer};

pub(crate) fn serialize_path_lossy<S: Serializer>(path: &Path, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&path.to_string_lossy())
}

pub(crate) fn serialize_opt_path_lossy<S: Serializer>(
    path: &Option<PathBuf>,
    s: S,
) -> Result<S::Ok, S::Error> {
    match path {
        Some(p) => s.serialize_some(&p.to_string_lossy()),
        None => s.serialize_none(),
    }
}

/// Diagnostic severity level reported by script parsing and pack validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
}

impl fmt::Display for DiagnosticSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error => f.write_str("error"),
            Self::Warning => f.write_str("warning"),
        }
    }
}

/// Structured compiler or pack-validation diagnostic with optional source snippet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub severity: DiagnosticSeverity,
    pub code: String,
    #[serde(serialize_with = "serialize_opt_path_lossy")]
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub span_len: usize,
    pub message: String,
    pub source_line: Option<String>,
    pub suggestion: Option<String>,
}

impl Diagnostic {
    /// Constructs an error diagnostic with mandatory code and message.
    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: DiagnosticSeverity::Error,
            code: code.into(),
            file: None,
            line: None,
            column: None,
            span_len: 1,
            message: message.into(),
            source_line: None,
            suggestion: None,
        }
    }

    /// Constructs a warning diagnostic with mandatory code and message.
    pub fn warning(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            code: code.into(),
            file: None,
            line: None,
            column: None,
            span_len: 1,
            message: message.into(),
            source_line: None,
            suggestion: None,
        }
    }

    /// Attaches source file path metadata.
    pub fn with_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.file = Some(file.into());
        self
    }

    /// Attaches optional 1-based line, 1-based column, character span length, and raw source line.
    pub fn with_location(
        mut self,
        line: usize,
        column: usize,
        span_len: usize,
        source_line: Option<String>,
    ) -> Self {
        self.line = Some(line);
        self.column = Some(column);
        self.span_len = span_len.max(1);
        self.source_line = source_line;
        self
    }

    /// Attaches a remediation hint shown on a `help:` line.
    pub fn with_suggestion(mut self, suggestion: impl Into<String>) -> Self {
        self.suggestion = Some(suggestion.into());
        self
    }

    /// Formats the diagnostic in compiler style with location, gutter snippet, carets, and help.
    pub fn format_human(&self) -> String {
        let mut out = format!("{}[{}]: {}", self.severity, self.code, self.message);
        if let Some(file) = &self.file {
            match (self.line, self.column) {
                (Some(line), Some(col)) => {
                    let _ = write!(out, "\n  --> {}:{line}:{col}", file.display());
                }
                (Some(line), None) => {
                    let _ = write!(out, "\n  --> {}:{line}", file.display());
                }
                (None, _) => {
                    let _ = write!(out, "\n  --> {}", file.display());
                }
            }
        } else if let Some(line) = self.line {
            match self.column {
                Some(col) => {
                    let _ = write!(out, "\n  --> line {line}:{col}");
                }
                None => {
                    let _ = write!(out, "\n  --> line {line}");
                }
            }
        }

        let mut rendered_gutter = None;
        if let (Some(line), Some(src)) = (self.line, self.source_line.as_deref()) {
            let clean_src = src.trim_end_matches('\r');
            let line_str = line.to_string();
            let gutter_w = line_str.len().max(1);
            let _ = write!(out, "\n {:>gutter_w$} |", "");
            let _ = write!(out, "\n {line_str:>gutter_w$} | {clean_src}");
            if let Some(col) = self.column.filter(|&c| c >= 1) {
                let target_offset = col - 1;
                let mut prefix = String::new();
                let mut taken = 0usize;
                for ch in clean_src.chars().take(target_offset) {
                    prefix.push(if ch == '\t' { '\t' } else { ' ' });
                    taken += 1;
                }
                for _ in taken..target_offset {
                    prefix.push(' ');
                }
                let carets = "^".repeat(self.span_len.max(1));
                let _ = write!(out, "\n {:>gutter_w$} | {prefix}{carets}", "");
            }
            rendered_gutter = Some(gutter_w);
        }

        if let Some(help) = &self.suggestion {
            match rendered_gutter {
                Some(w) => {
                    let _ = write!(out, "\n {:>w$} = help: {help}", "");
                }
                None => {
                    let _ = write!(out, "\n  = help: {help}");
                }
            }
        }

        out
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_human())
    }
}

/// Aggregated validation output returned by pack and script validators.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ValidationReport {
    pub pack_ids: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Serialize)]
struct ValidationJsonEnvelope<'a> {
    ok: bool,
    strict: bool,
    error_count: usize,
    warning_count: usize,
    pack_ids: &'a [String],
    diagnostics: &'a [Diagnostic],
}

impl ValidationReport {
    pub fn error_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Warning)
            .count()
    }

    pub fn is_ok(&self) -> bool {
        self.error_count() == 0
    }

    pub fn is_ok_strict(&self, strict: bool) -> bool {
        self.error_count() == 0 && (!strict || self.warning_count() == 0)
    }

    /// Formats the validation report as machine-readable pretty JSON for editors and CI.
    pub fn to_json_pretty(&self, strict: bool) -> String {
        let envelope = ValidationJsonEnvelope {
            ok: self.is_ok_strict(strict),
            strict,
            error_count: self.error_count(),
            warning_count: self.warning_count(),
            pack_ids: &self.pack_ids,
            diagnostics: &self.diagnostics,
        };
        serde_json::to_string_pretty(&envelope).expect("ValidationReport serialization cannot fail")
    }

    pub fn format_human(&self) -> String {
        self.format_human_strict(false)
    }

    pub fn format_human_strict(&self, strict: bool) -> String {
        let mut sections: Vec<String> = self
            .diagnostics
            .iter()
            .map(Diagnostic::format_human)
            .collect();
        let errors = self.error_count();
        let warnings = self.warning_count();
        let packs = if self.pack_ids.is_empty() {
            "0 pack(s)".to_string()
        } else {
            format!(
                "{} pack(s) ({})",
                self.pack_ids.len(),
                self.pack_ids.join(" -> ")
            )
        };
        if errors == 0 && (!strict || warnings == 0) {
            sections.push(format!(
                "validation passed: {packs}, {errors} error(s), {warnings} warning(s)"
            ));
        } else if errors == 0 {
            sections.push(format!(
                "validation failed (--strict): {packs}, {errors} error(s), {warnings} warning(s)"
            ));
        } else {
            sections.push(format!(
                "validation failed: {packs}, {errors} error(s), {warnings} warning(s)"
            ));
        }
        sections.join("\n\n")
    }
}

/// Returns the closest candidate identifier within a tuned case-insensitive edit-distance threshold.
pub fn suggest_closest<'a, I>(needle: &str, candidates: I) -> Option<String>
where
    I: IntoIterator<Item = &'a str>,
{
    if needle.is_empty() {
        return None;
    }
    let needle_chars: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    let needle_len = needle_chars.len();
    let max_dist = match needle_len {
        0 => return None,
        1..=2 => 1,
        3..=6 => 2,
        _ => (needle_len / 3).clamp(2, 4),
    };

    let mut best: Option<(usize, &str)> = None;
    let mut prev = Vec::new();
    let mut curr = Vec::new();

    for cand in candidates {
        if cand.is_empty() || cand == needle {
            continue;
        }
        let cand_chars: Vec<char> = cand.chars().flat_map(char::to_lowercase).collect();
        if cand_chars.len().abs_diff(needle_len) > max_dist {
            continue;
        }
        let dist = levenshtein(&needle_chars, &cand_chars, &mut prev, &mut curr);
        if dist <= max_dist
            && best.is_none_or(|(best_dist, best_str)| (dist, cand) < (best_dist, best_str))
        {
            best = Some((dist, cand));
        }
    }

    best.map(|(_, s)| s.to_string())
}

fn levenshtein(a: &[char], b: &[char], prev: &mut Vec<usize>, curr: &mut Vec<usize>) -> usize {
    prev.clear();
    prev.extend(0..=b.len());
    curr.resize(b.len() + 1, 0);

    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(prev, curr);
    }

    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggest_closest_matches_case_insensitive_typos_and_breaks_ties_deterministically() {
        let cmds = ["say", "choice", "set_flag", "give_item", "start_battle"];
        assert_eq!(suggest_closest("sayy", cmds), Some("say".to_string()));
        assert_eq!(
            suggest_closest("SET_FLG", cmds),
            Some("set_flag".to_string())
        );
        assert_eq!(
            suggest_closest("strat_batle", cmds),
            Some("start_battle".to_string())
        );
        assert_eq!(suggest_closest("completely_unrelated_id", cmds), None);
        assert_eq!(suggest_closest("", cmds), None);

        // Deterministic lexicographic tie-breaking when distances match.
        let tied = ["beta", "alpha"];
        assert_eq!(suggest_closest("alphi", tied), Some("alpha".to_string()));
        let tied_eq = ["z_flag", "a_flag"];
        assert_eq!(
            suggest_closest("x_flag", tied_eq),
            Some("a_flag".to_string())
        );
    }

    #[test]
    fn diagnostic_format_handles_utf8_columns_safely() {
        let diag = Diagnostic::error("script.missing_dialogue", "missing dialogue 'héro'")
            .with_file("scripts/intro.script")
            .with_location(12, 13, 6, Some("  say(\"café\", \"héro\")".to_string()))
            .with_suggestion("did you mean `hero`?");

        let formatted = diag.format_human();
        assert!(formatted.contains("error[script.missing_dialogue]"));
        assert!(formatted.contains("scripts/intro.script:12:13"));
        assert!(formatted.contains("12 |   say(\"café\", \"héro\")"));
        assert!(formatted.contains("|             ^^^^^^"));
        assert!(formatted.contains("help: did you mean `hero`?"));
    }

    #[test]
    fn validation_report_to_json_pretty_includes_status_counts_and_diagnostics() {
        let report = ValidationReport {
            pack_ids: vec!["sandbox".to_string(), "my_addon".to_string()],
            diagnostics: vec![
                Diagnostic::warning("script.unknown_flag", "unknown flag 'typo'")
                    .with_file("scripts/intro.script")
                    .with_location(3, 5, 4, Some("  if flag(\"typo\") {".to_string()))
                    .with_suggestion("did you mean `intro_done`?"),
            ],
        };
        let lenient: serde_json::Value =
            serde_json::from_str(&report.to_json_pretty(false)).expect("parse lenient json");
        assert_eq!(lenient["ok"], true);
        assert_eq!(lenient["strict"], false);
        assert_eq!(lenient["error_count"], 0);
        assert_eq!(lenient["warning_count"], 1);
        assert_eq!(lenient["diagnostics"][0]["severity"], "warning");
        assert_eq!(lenient["diagnostics"][0]["code"], "script.unknown_flag");
        assert_eq!(
            lenient["diagnostics"][0]["suggestion"],
            "did you mean `intro_done`?"
        );

        let strict: serde_json::Value =
            serde_json::from_str(&report.to_json_pretty(true)).expect("parse strict json");
        assert_eq!(strict["ok"], false);
        assert_eq!(strict["strict"], true);
    }

    #[cfg(unix)]
    #[test]
    fn validation_report_to_json_pretty_handles_non_utf8_unix_paths_without_panicking() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let weird = PathBuf::from(OsString::from_vec(vec![b's', b'c', 0xFE, b'r']));
        let report = ValidationReport {
            pack_ids: vec!["sandbox".to_string()],
            diagnostics: vec![Diagnostic::error("vfs.read", "bad file").with_file(weird)],
        };
        let parsed: serde_json::Value =
            serde_json::from_str(&report.to_json_pretty(false)).expect("valid json");
        assert!(parsed["diagnostics"][0]["file"].as_str().is_some());
    }
}
