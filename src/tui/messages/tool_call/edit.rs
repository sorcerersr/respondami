//! Edit tool call rendering.
//!
//! Parses edit tool call results into structured data: path, list of edits (oldText/newText),
//! and error status. Implements `ToolCallRender` for diff-style chat display.
//!
//! On success the result's unified diff (see `crate::tools::edit_diff::generate_diff`)
//! is parsed once into a [`DiffLine`] vector. When no hunk parses — the
//! sub-80-byte `Edits applied to …` summary, a malformed header, or an
//! unclassifiable line — the vector falls back to the raw `oldText`/`newText`
//! blocks as [`DiffLine::OldFallback`] / [`DiffLine::NewFallback`] lines.

use super::ToolCallRender;
use crate::tui::theme::Theme;
use ratatui::text::{Line, Span};

/// A single text replacement edit.
#[derive(Debug, Clone)]
pub struct EditDiff {
    pub old_text: String,
    pub new_text: String,
}

/// One display line of an edit result, parsed from the unified diff when
/// available, or rebuilt from the raw edit blocks as a fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    /// A verbatim `@@ -a,b +c,d @@` hunk header.
    HunkHeader(String),
    /// A space-prefixed context line, numbered on the new file.
    Context { new_lineno: u32, text: String },
    /// A `+` line, numbered on the new file.
    Add { new_lineno: u32, text: String },
    /// A `-` line; unnumbered, does not advance the new-file counter.
    Remove { text: String },
    /// One line of an `oldText` block (fallback view only).
    OldFallback(String),
    /// One line of a `newText` block (fallback view only).
    NewFallback(String),
}

/// Parsed data for an `edit` tool call.
#[derive(Debug, Clone)]
pub struct EditToolCall {
    pub path: String,
    pub edits: Vec<EditDiff>,
    pub has_error: bool,
    pub error_message: Option<String>,
    /// User-initiated cancellation (Esc) — header shows `⚠ cancelled`.
    pub cancelled: bool,
    pub expanded: bool,
    /// Diff lines for successful edits; empty on error.
    pub diff: Vec<DiffLine>,
}

impl EditToolCall {
    #[must_use]
    pub fn from_args(
        result: &str,
        has_error: bool,
        cancelled: bool,
        tool_args: Option<&serde_json::Value>,
        expanded: bool,
    ) -> Self {
        let path = tool_args
            .and_then(|a| a.get("path").and_then(|v| v.as_str()))
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .to_string();

        if has_error {
            return Self {
                path,
                edits: Vec::new(),
                has_error: true,
                error_message: Some(result.to_string()),
                cancelled,
                expanded,
                diff: Vec::new(),
            };
        }

        let edits = tool_args
            .and_then(|a| a.get("edits"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|e| {
                        let old_text = e.get("oldText")?.as_str()?.to_string();
                        let new_text = e.get("newText")?.as_str()?.to_string();
                        Some(EditDiff { old_text, new_text })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let diff = parse_diff(result).unwrap_or_else(|| fallback_diff(&edits));

        Self {
            path,
            edits,
            has_error,
            error_message: None,
            cancelled,
            expanded,
            diff,
        }
    }
}

/// Build the fallback diff from raw edit blocks: `-` for `oldText` lines,
/// `+` for `newText` lines, in edit order.
fn fallback_diff(edits: &[EditDiff]) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    for edit in edits {
        for line in edit.old_text.lines() {
            lines.push(DiffLine::OldFallback(line.to_string()));
        }
        for line in edit.new_text.lines() {
            lines.push(DiffLine::NewFallback(line.to_string()));
        }
    }
    lines
}

/// Parse the diff body of a successful edit result
/// (`Successfully replaced N block(s) in {path}.\n\n{unified diff}`).
///
/// Returns `None` — caller falls back to the raw edit blocks — when there is
/// no blank-line-separated body, no hunk, a malformed hunk header, or any
/// line that is not `---`/`+++`/`@@`/space/`+`/`-` prefixed.
fn parse_diff(result: &str) -> Option<Vec<DiffLine>> {
    let body = result.split_once("\n\n").map(|(_, body)| body)?;
    let mut lines: Vec<DiffLine> = Vec::new();
    let mut saw_hunk = false;
    let mut new_lineno: Option<u32> = None;
    // (old, new) line counts the current hunk header promises, and the
    // counts seen so far; a mismatch invalidates the whole diff.
    let mut expected: Option<(usize, usize)> = None;
    let mut seen: (usize, usize) = (0, 0);

    for line in body.lines() {
        if !saw_hunk && (line.starts_with("--- ") || line.starts_with("+++ ")) {
            continue;
        }
        if line == "\\ No newline at end of file" {
            // Qualifies the preceding +/- line; carries no counts of its own.
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ ") {
            // `@@ -a[,b] +c[,d] @@ …` — exactly two ranges, `-` then `+`,
            // each `digits` or `digits,digits`; the `+` start comes from the
            // range, never the function fragment.
            let (range, _fragment) = rest.split_once(" @@")?;
            let tokens: Vec<&str> = range.split_whitespace().collect();
            if tokens.len() != 2 {
                return None;
            }
            let (_, old_count) = parse_range(tokens[0], '-')?;
            let (new_start, new_count) = parse_range(tokens[1], '+')?;
            if expected.is_some_and(|e| e != seen) {
                return None;
            }
            expected = Some((old_count, new_count));
            seen = (0, 0);
            saw_hunk = true;
            new_lineno = Some(new_start);
            lines.push(DiffLine::HunkHeader(line.to_string()));
            continue;
        }
        let next = new_lineno?;
        match line.chars().next() {
            Some(' ') => {
                seen.0 += 1;
                seen.1 += 1;
                lines.push(DiffLine::Context {
                    new_lineno: next,
                    text: line[1..].to_string(),
                });
                new_lineno = Some(next.checked_add(1)?);
            }
            Some('+') => {
                seen.1 += 1;
                lines.push(DiffLine::Add {
                    new_lineno: next,
                    text: line[1..].to_string(),
                });
                new_lineno = Some(next.checked_add(1)?);
            }
            Some('-') => {
                seen.0 += 1;
                lines.push(DiffLine::Remove {
                    text: line[1..].to_string(),
                });
            }
            _ => return None,
        }
    }

    (saw_hunk && expected.is_none_or(|e| e == seen)).then_some(lines)
}

/// Parse a `±start` or `±start,count` range token. A missing count means 1.
fn parse_range(token: &str, sign: char) -> Option<(u32, usize)> {
    let digits = token.strip_prefix(sign)?;
    let mut parts = digits.split(',');
    let start: u32 = parts.next()?.parse().ok()?;
    let count = match parts.next() {
        Some(count) => count.parse().ok()?,
        None => 1,
    };
    if parts.next().is_some() || (start == 0 && count > 0) {
        return None;
    }
    Some((start, count))
}

/// Gutter width for a diff: decimal digits of the largest new-file line
/// number present, minimum 1 (fallback-only diffs have no numbers).
fn gutter_width(diff: &[DiffLine]) -> usize {
    diff.iter()
        .filter_map(|line| match line {
            DiffLine::Context { new_lineno, .. } | DiffLine::Add { new_lineno, .. } => {
                Some(new_lineno)
            }
            _ => None,
        })
        .map(|n| n.checked_ilog10().map_or(1, |d| d as usize + 1))
        .max()
        .unwrap_or(0)
        .max(1)
}

/// Plain-text form of one diff line: `  42 +text`, `  42  text`, `     -text`,
/// hunk headers verbatim, fallbacks as `-`/`+` lines.
fn diff_line_text(line: &DiffLine, width: usize) -> String {
    match line {
        DiffLine::HunkHeader(header) => header.clone(),
        DiffLine::Context { new_lineno, text } => {
            format!("{new_lineno:>width$}  {text}")
        }
        DiffLine::Add { new_lineno, text } => {
            format!("{new_lineno:>width$} +{text}")
        }
        DiffLine::Remove { text } => format!("{} -{text}", " ".repeat(width)),
        DiffLine::OldFallback(text) => format!("{} -{text}", " ".repeat(width)),
        DiffLine::NewFallback(text) => format!("{} +{text}", " ".repeat(width)),
    }
}

/// Style for one diff line: `+` green, `-` red-orange, everything else muted.
fn diff_line_style(line: &DiffLine, theme: &Theme) -> ratatui::style::Style {
    match line {
        DiffLine::Add { .. } | DiffLine::NewFallback(_) => theme.tool_diff_add_style(),
        DiffLine::Remove { .. } | DiffLine::OldFallback(_) => theme.tool_diff_remove_style(),
        DiffLine::HunkHeader(_) | DiffLine::Context { .. } => theme.tool_meta_style(),
    }
}

impl ToolCallRender for EditToolCall {
    fn content_lines(&self) -> Vec<String> {
        if self.has_error {
            let mut lines = vec![format!("Failed to edit {path}", path = self.path)];
            if let Some(ref err) = self.error_message {
                lines.push(format!("⚠ {err}"));
            }
            return lines;
        }
        let width = gutter_width(&self.diff);
        self.diff
            .iter()
            .map(|line| diff_line_text(line, width))
            .collect()
    }

    fn content_lines_styled(&self, theme: &Theme) -> Option<Vec<Line<'static>>> {
        if self.has_error {
            return None;
        }
        let width = gutter_width(&self.diff);
        Some(
            self.diff
                .iter()
                .map(|line| {
                    Line::from(Span::styled(
                        diff_line_text(line, width),
                        diff_line_style(line, theme),
                    ))
                })
                .collect(),
        )
    }

    fn is_expanded(&self) -> bool {
        self.expanded
    }
}
