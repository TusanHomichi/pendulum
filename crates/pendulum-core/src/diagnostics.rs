use std::fmt;
use std::path::{Path, PathBuf};

use kit_diag::Severity;
use kit_diag::suggest::closest_case_insensitive;
use kit_diag::text::{TextSpan, render_text_diagnostic};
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
        let severity = match self.severity {
            DiagnosticSeverity::Error => Severity::Error,
            DiagnosticSeverity::Warning => Severity::Warning,
        };
        let span = if self.file.is_some() || self.line.is_some() {
            Some(TextSpan {
                file: self.file.as_ref().map(|f| f.display().to_string()),
                line: self.line,
                column: self.column,
                len: self.span_len.max(1),
            })
        } else {
            None
        };
        render_text_diagnostic(
            severity,
            &self.code,
            &self.message,
            span.as_ref(),
            self.source_line.as_deref(),
            self.suggestion.as_deref(),
        )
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
    closest_case_insensitive(needle, candidates).map(str::to_owned)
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
