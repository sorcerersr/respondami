//! Subagent card — the `agent` tool call's nested transcript display.
//!
//! A `ToolCallVariant::Subagent` message: a pinned status bar
//! (`agent · <name>` + status + context %) over a body that is either the
//! child's **ordered transcript** (while the run is live) or the child's
//! **final message** in full (once it finishes, unbounded in height).
//!
//! The transcript is built entirely from *streaming* events; the two `Save*`
//! events are persistence-only. Prose contributes its first line, reasoning
//! contributes its token count, and tool calls keep the arguments they were
//! made with plus a short outcome token.
//!
//! Rust guideline compliant 2026-12-06

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use ratatui_widgets::FilledHeaderBar;

use super::{TruncCut, tail_truncate, trunc_cut_for, truncate_to};
use crate::agent::token_estimation::TokenEstimator;
use crate::tui::theme::Theme;

/// Content rows the live card shows (2 header + this = 17 lines total). The
/// finished card drops this cap and renders the whole result.
const SUBAGENT_MAX_CONTENT_LINES: usize = 15;

/// Display columns the tool-name field occupies in a transcript row.
const NAME_COLUMNS: usize = 10;

/// Columns a transcript row spends before its target: the `▸ ` marker, the
/// tool name, the status marker, and one space. Must stay in sync with
/// [`tool_row`], which derives its padding from [`NAME_COLUMNS`].
///
/// There is no leading indent: `FilledHeaderBar` renders its body with
/// `Wrap { trim: true }`, which strips leading whitespace, so an indent in the
/// string would only desynchronize the logical row from the rendered one.
const ROW_PREFIX_COLUMNS: usize = 2 + NAME_COLUMNS + 1 + 1;

/// Columns between a target and its outcome token.
const OUTCOME_GAP: usize = 2;

/// Terminal state of a subagent run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentStatus {
    /// The child agent loop is running.
    Running,
    /// The child finished normally (possibly step-limited).
    Done,
    /// The user cancelled the child (Esc).
    Cancelled,
    /// The child failed (provider error, compaction failure).
    Error,
}

impl SubagentStatus {
    /// The status word shown in the pinned status bar.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
            Self::Error => "error",
        }
    }

    /// Build the terminal status from a tool-call outcome.
    #[must_use]
    pub fn from_outcome(has_error: bool, cancelled: bool) -> Self {
        if has_error {
            Self::Error
        } else if cancelled {
            Self::Cancelled
        } else {
            Self::Done
        }
    }
}

/// A nested tool call inside the subagent transcript.
#[derive(Debug, Clone)]
pub struct NestedToolCall {
    /// The provider's tool-call id, used to match a result back to its call.
    /// Empty when the call arrived without one (streaming has not emitted it).
    pub id: String,
    /// Tool name (`read`, `bash`, `write`, `edit`, `activate_skill`).
    pub name: String,
    /// Human-readable target (path, command, skill name). Never overwritten by
    /// the call's output — the row keeps what the child asked for.
    pub target: String,
    /// `true` while the call is executing.
    pub pending: bool,
    /// `true` when the call failed.
    pub has_error: bool,
    /// `true` when the user cancelled the call (Esc). The agent loop sets
    /// `has_error` *and* `cancelled` together for a cancellation, so the row
    /// needs this to tell "the tool broke" from "the user stopped it".
    pub cancelled: bool,
    /// Short outcome token (`exit 0`, `412 lines`, `2 edits`, `error`). `None`
    /// until the call finishes; empty when nothing could be derived.
    pub outcome: Option<String>,
}

impl NestedToolCall {
    /// Build a nested row from a tool-call id, a tool name, and its args.
    #[must_use]
    pub fn from_args(id: &str, name: &str, args: &serde_json::Value) -> Self {
        let target = match name {
            "bash" => args
                .get("command")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string(),
            "read" | "write" | "edit" => args
                .get("path")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string(),
            "activate_skill" => args
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string(),
            "grep" | "find" => args
                .get("pattern")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string(),
            "ls" => args
                .get("path")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(".")
                .to_string(),
            _ => "unknown".to_string(),
        };
        Self {
            id: id.to_string(),
            name: name.to_string(),
            target,
            pending: true,
            has_error: false,
            cancelled: false,
            outcome: None,
        }
    }
}

/// One row of the subagent's ordered transcript.
///
/// The variants interleave in the order the child produced them; that ordering
/// is the whole point of the transcript.
#[derive(Debug, Clone)]
pub enum TranscriptEntry {
    /// A nested tool call, with its outcome once the call finishes.
    Tool(NestedToolCall),
    /// Assistant prose — rendered as its **first line only**.
    Text {
        /// The accumulated prose chunk.
        text: String,
    },
    /// Reasoning — rendered as its token count only, never its text.
    Reasoning {
        /// The accumulated reasoning chunk.
        text: String,
    },
}

/// A short outcome token for a finished nested tool call.
///
/// Every parse is guarded: an unparseable result falls back to the result's
/// line count. `cancelled` and `has_error` take precedence over anything
/// parsed, so a failed call never shows a misleading success token.
///
/// # Examples of the derivations
///
/// - `bash` → the trailing `Exit code: N` line becomes `exit N`
/// - `read` → `Showing lines 100-149 of 400:` becomes `50 lines`
/// - `write` → `Successfully wrote 412 bytes to …` becomes `412 bytes`
/// - `edit` → `Successfully replaced 2 block(s) in …` becomes `2 edits`
/// - `grep` → `N matches in M file(s)` becomes `N matches`; `No matches found`
///   becomes `no matches`
/// - `find` / `ls` → `N files` / `N entries` headers pass through validated;
///   `No files found` becomes `no files`, `Directory is empty` becomes `empty`
#[must_use]
pub(crate) fn outcome_token(
    tool_name: &str,
    result: &str,
    has_error: bool,
    cancelled: bool,
) -> String {
    if cancelled {
        return "cancelled".to_string();
    }
    if has_error {
        return "error".to_string();
    }
    let parsed = match tool_name {
        "bash" => bash_exit_token(result),
        "read" => read_lines_token(result),
        "write" => write_bytes_token(result),
        "edit" => edit_blocks_token(result),
        "grep" => grep_matches_token(result),
        "find" | "ls" => count_noun_token(result),
        _ => None,
    };
    parsed.unwrap_or_else(|| line_count_token(result))
}

/// `Exit code: N` trailer → `exit N`. Absent on the timeout path.
fn bash_exit_token(result: &str) -> Option<String> {
    let code = result.lines().last()?.strip_prefix("Exit code: ")?.trim();
    Some(format!("exit {code}"))
}

/// `Showing lines X-Y of Z:` header → `Y - X + 1` lines.
fn read_lines_token(result: &str) -> Option<String> {
    let first = result.lines().next()?;
    let rest = first.strip_prefix("Showing lines ")?.strip_suffix(':')?;
    let (start, end) = rest.split_once('-')?;
    let start: u64 = start.trim().parse().ok()?;
    let end: u64 = end.split_whitespace().next()?.parse().ok()?;
    let count = end.saturating_sub(start).saturating_add(1);
    Some(if count == 1 {
        "1 line".to_string()
    } else {
        format!("{count} lines")
    })
}

/// `Successfully wrote N bytes to …` → `N bytes`.
fn write_bytes_token(result: &str) -> Option<String> {
    let first = result.lines().next()?;
    let bytes = first
        .strip_prefix("Successfully wrote ")?
        .split_whitespace()
        .next()?;
    Some(format!("{bytes} bytes"))
}

/// `Successfully replaced N block(s) in …` → `1 edit` / `N edits`.
fn edit_blocks_token(result: &str) -> Option<String> {
    let first = result.lines().next()?;
    let count: u64 = first
        .strip_prefix("Successfully replaced ")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(if count == 1 {
        "1 edit".to_string()
    } else {
        format!("{count} edits")
    })
}

/// `N matches in M file(s)` header → `N matches` (singularized, file count
/// dropped); `No matches found` → `no matches`.
fn grep_matches_token(result: &str) -> Option<String> {
    let first = result.lines().next()?;
    if first == "No matches found" {
        return Some("no matches".to_string());
    }
    let mut parts = first.split_whitespace();
    let count: u64 = parts.next()?.parse().ok()?;
    let noun = parts.next()?;
    if !matches!(noun, "match" | "matches") || parts.next() != Some("in") {
        return None;
    }
    let _files: u64 = parts.next()?.parse().ok()?;
    if !matches!(parts.next(), Some("file" | "files")) || parts.next().is_some() {
        return None;
    }
    Some(if count == 1 {
        "1 match".to_string()
    } else {
        format!("{count} matches")
    })
}

/// `find`/`ls` result header → itself when it is a validated count noun
/// (`1 file`, `N directories`, `N entries`); empty results map to `no files`
/// (`find`) or `empty` (`ls`). The two tools' headers are disjoint, so one
/// parser serves both.
fn count_noun_token(result: &str) -> Option<String> {
    let first = result.lines().next()?;
    if first == "No files found" {
        return Some("no files".to_string());
    }
    if first == "Directory is empty" {
        return Some("empty".to_string());
    }
    let mut parts = first.split_whitespace();
    let _: u64 = parts.next()?.parse().ok()?;
    let noun = parts.next()?;
    if !matches!(
        noun,
        "file" | "files" | "directory" | "directories" | "entry" | "entries"
    ) || parts.next().is_some()
    {
        return None;
    }
    Some(first.to_string())
}

/// Fallback: the result's line count. An empty result yields no token.
fn line_count_token(result: &str) -> String {
    let lines = result.lines().count();
    match lines {
        0 => String::new(),
        1 => "1 line".to_string(),
        n => format!("{n} lines"),
    }
}

/// A subagent card: pinned status bar + transcript body.
#[derive(Debug, Clone)]
pub struct SubagentToolCall {
    /// The `agent` tool call's `tool_call_id` (the subagent's id; used to
    /// route the parent's `ToolCallDone` to the right card).
    pub id: String,
    /// Subagent name (`review`, `research`).
    pub name: String,
    /// The task the subagent was given.
    pub task: String,
    /// Terminal state of the run.
    pub status: SubagentStatus,
    /// `true` when the step budget was exhausted (partial answer).
    pub step_limited: bool,
    /// The subagent's final result (set when the run ends).
    pub result: Option<String>,
    /// Current context tokens (last `Usage`'s `prompt_tokens`).
    pub prompt_tokens: u32,
    /// The model's context window (inherited from the parent).
    pub context_window: u32,
    /// The child's ordered transcript, in production order.
    pub transcript: Vec<TranscriptEntry>,
}

impl SubagentToolCall {
    /// Create a running card from an `agent` tool call's args.
    #[must_use]
    pub fn new(id: &str, name: &str, task: &str, context_window: u32) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            task: task.to_string(),
            status: SubagentStatus::Running,
            step_limited: false,
            result: None,
            prompt_tokens: 0,
            context_window,
            transcript: Vec::new(),
        }
    }

    /// Append a prose chunk, merging into the trailing prose row.
    ///
    /// One assistant message stays one row. Accumulation stops once the first
    /// line is closed: the row renders that line only, and keeping the rest would
    /// retain the whole answer twice (the finished body carries it as `result`)
    /// just to display one truncated row.
    pub fn push_text(&mut self, chunk: &str) {
        match self.transcript.last_mut() {
            Some(TranscriptEntry::Text { text }) if !text.contains('\n') => text.push_str(chunk),
            Some(TranscriptEntry::Text { .. }) => {}
            _ => self.transcript.push(TranscriptEntry::Text {
                text: chunk.to_string(),
            }),
        }
    }

    /// Open a new reasoning row for the block that is starting.
    ///
    /// The provider emits `ThinkingStart` per thinking block, so two adjacent
    /// blocks must not merge: the row's token count is how much that block cost,
    /// and merging would report one row whose count is the sum — hiding how many
    /// thinking steps the subagent took.
    ///
    /// Distinct from [`Self::push_reasoning`] on purpose. Routing an empty chunk
    /// through that instead would also let a stray empty `Reasoning` delta open a
    /// row of its own, rendering a phantom "0 tokens" row.
    pub fn start_reasoning_block(&mut self) {
        self.transcript.push(TranscriptEntry::Reasoning {
            text: String::new(),
        });
    }

    /// Append a reasoning chunk, merging into the trailing reasoning row.
    pub fn push_reasoning(&mut self, chunk: &str) {
        match self.transcript.last_mut() {
            Some(TranscriptEntry::Reasoning { text }) => text.push_str(chunk),
            _ => self.transcript.push(TranscriptEntry::Reasoning {
                text: chunk.to_string(),
            }),
        }
    }

    /// Push a nested tool-call row from the call's streaming args.
    pub fn push_tool(&mut self, id: &str, name: &str, args: &serde_json::Value) {
        self.transcript
            .push(TranscriptEntry::Tool(NestedToolCall::from_args(
                id, name, args,
            )));
    }

    /// Record a finished tool call: clear `pending` and set its outcome token.
    ///
    /// Matches the row by `tool_call_id` when the id is non-empty. That match is
    /// what keeps attribution correct if tool execution ever stops being
    /// sequential — `src/agent/mod.rs` awaits each call in turn today, but
    /// nothing enforces that, and a mismatch would silently hand one call's
    /// outcome to another row. The backwards scan for the most recent *pending*
    /// row stays as the fallback for id-less rows, and covers prose arriving
    /// between a call finishing and its result being recorded.
    pub fn finish_tool(
        &mut self,
        tool_call_id: &str,
        result: &str,
        has_error: bool,
        cancelled: bool,
    ) {
        let pending = |e: &TranscriptEntry| matches!(e, TranscriptEntry::Tool(c) if c.pending);
        let by_id = (!tool_call_id.is_empty()).then(|| {
            self.transcript.iter().rposition(|e| {
                pending(e) && matches!(e, TranscriptEntry::Tool(c) if c.id == tool_call_id)
            })
        });
        let Some(idx) = by_id
            .flatten()
            .or_else(|| self.transcript.iter().rposition(pending))
        else {
            return;
        };
        let Some(TranscriptEntry::Tool(call)) = self.transcript.get_mut(idx) else {
            return;
        };
        call.pending = false;
        call.has_error = has_error;
        call.cancelled = cancelled;
        call.outcome = Some(outcome_token(&call.name, result, has_error, cancelled));
    }

    /// The context usage percentage (0–100); 0 when the window is unknown.
    #[must_use]
    pub fn percent(&self) -> u32 {
        if self.context_window == 0 {
            return 0;
        }
        let pct = (self.prompt_tokens as u64 * 100) / self.context_window as u64;
        pct.min(100) as u32
    }

    /// The status bar text: `agent · <name>  <status>  <pct>% / <window>`.
    #[must_use]
    pub fn header_text(&self) -> String {
        let window = format_tokens(self.context_window);
        if self.step_limited {
            format!(
                "agent · {}  {} (step limit)  {}% / {window}",
                self.name,
                self.status.label(),
                self.percent()
            )
        } else {
            format!(
                "agent · {}  {}  {}% / {window}",
                self.name,
                self.status.label(),
                self.percent()
            )
        }
    }

    /// The status bar color: error on error, warning on cancel, subagent otherwise.
    #[must_use]
    pub fn header_color(&self, theme: &Theme) -> ratatui::style::Color {
        match self.status {
            SubagentStatus::Error => theme.error,
            SubagentStatus::Cancelled => theme.warning,
            _ => theme.status_subagent,
        }
    }

    /// The live body: the task, then the ordered transcript, bottom-followed
    /// into `SUBAGENT_MAX_CONTENT_LINES` rows.
    ///
    /// The task is not pinned — it sits at the top and scrolls off as the
    /// transcript grows. `width` is the card's full width; rows are truncated
    /// to `width - 2` (the border padding) so nothing wraps and the card keeps
    /// its fixed geometry.
    #[must_use]
    pub fn content_lines(
        &self,
        theme: &Theme,
        est: &TokenEstimator,
        width: usize,
    ) -> Vec<Line<'static>> {
        let body_width = width.saturating_sub(2);

        let mut lines: Vec<Line<'static>> = self
            .task
            .lines()
            .map(|line| {
                Line::from(Span::styled(
                    tail_truncate(line, body_width),
                    theme.text_dim_style(),
                ))
            })
            .collect();
        lines.push(Line::from(""));

        for entry in &self.transcript {
            match entry {
                TranscriptEntry::Tool(call) => lines.push(tool_row(call, theme, body_width)),
                TranscriptEntry::Text { text } => {
                    // First line only, truncated to the body width: a row that
                    // wraps would break the card's fixed geometry. A blank first
                    // line still renders a row, because skipping it would desync
                    // the stream's ordering.
                    let first = text.lines().next().unwrap_or("");
                    lines.push(Line::from(Span::styled(
                        tail_truncate(first, body_width),
                        theme.tool_content_style(),
                    )));
                }
                TranscriptEntry::Reasoning { text } => {
                    lines.push(reasoning_row(text, theme, est, body_width));
                }
            }
        }

        // Bottom-follow: keep the newest rows; the task scrolls off the top.
        // The marker replaces one content row, so the card is always exactly
        // SUBAGENT_MAX_CONTENT_LINES rows tall.
        let mut result: Vec<Line<'static>> = if lines.len() > SUBAGENT_MAX_CONTENT_LINES {
            let above = lines.len() - (SUBAGENT_MAX_CONTENT_LINES - 1);
            let mut r = Vec::with_capacity(SUBAGENT_MAX_CONTENT_LINES);
            r.push(Line::from(Span::styled(
                tail_truncate(&format!("... ({above} lines above)"), body_width),
                theme.tool_truncated_style(),
            )));
            r.extend(lines[lines.len() - (SUBAGENT_MAX_CONTENT_LINES - 1)..].to_vec());
            r
        } else {
            lines
        };

        while result.len() < SUBAGENT_MAX_CONTENT_LINES {
            result.push(Line::from(""));
        }
        result
    }

    /// The finished body: the subagent's final message in full.
    ///
    /// Unbounded by design — the interleaved transcript is discarded once the
    /// run ends, and the answer is what the reader came for.
    ///
    /// Callers gate this on [`Self::has_final_result`], not on `status`: the
    /// status turns terminal before `result` is written, and a card in that
    /// window must keep showing its transcript rather than the placeholder.
    #[must_use]
    pub fn final_lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        let text = self
            .result
            .as_deref()
            .filter(|r| !r.trim().is_empty())
            .unwrap_or("(no output)");
        text.lines()
            .map(|line| Line::from(Span::styled(line.to_string(), theme.tool_content_style())))
            .collect()
    }

    /// Whether the finished body is available to render.
    ///
    /// `status` flips to a terminal value on the child's `Subagent{Done}`, but
    /// `result` is written later by the *parent's* `ToolCallDone` (the oneshot
    /// has to resolve first). Gating on status alone therefore renders a
    /// completed card as `(no output)` for at least one frame — the draw runs at
    /// the top of every event-loop iteration, before that later event lands.
    /// Both the render and the height path gate on this instead, so they cannot
    /// drift apart.
    #[must_use]
    pub fn has_final_result(&self) -> bool {
        self.result.is_some()
    }

    /// Render the card into the buffer.
    pub fn render_into(&self, area: Rect, buf: &mut Buffer, theme: &Theme, est: &TokenEstimator) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let content = if self.has_final_result() {
            self.final_lines(theme)
        } else {
            self.content_lines(theme, est, area.width as usize)
        };
        let header = self.header_text();
        let widget = FilledHeaderBar::new(&header)
            .header_color(self.header_color(theme))
            .border_color(self.header_color(theme))
            .content(content)
            .collapsed(false)
            .content_bg(theme.bg)
            .content_fg(theme.text);
        widget.render_into(area, buf);
    }
}

/// Build one nested tool-call row, reserving room for the outcome token so the
/// token always survives.
///
/// Truncation direction follows the target kind: paths keep their tail (the
/// filename matters), commands keep their head (the leading verb matters).
fn tool_row(call: &NestedToolCall, theme: &Theme, body_width: usize) -> Line<'static> {
    // Cancellation outranks failure: the loop sets both flags for an Esc, and
    // painting a user-initiated stop as a red ✗ is the one signal the codebase
    // goes out of its way to keep distinct.
    let (marker, marker_style) = if call.pending {
        ("⋯", theme.tool_meta_style())
    } else if call.cancelled {
        ("⊘", theme.tool_meta_style())
    } else if call.has_error {
        ("✗", theme.error_style())
    } else {
        ("✓", theme.success_style())
    };
    let target_style = if call.has_error && !call.cancelled {
        theme.tool_error_content_style()
    } else {
        theme.tool_content_style()
    };

    // An empty outcome renders nothing, so it must not charge the budget either.
    let outcome_w = call
        .outcome
        .as_ref()
        .filter(|o| !o.is_empty())
        .map_or(0, |o| OUTCOME_GAP + o.width());
    let budget = body_width.saturating_sub(ROW_PREFIX_COLUMNS + outcome_w);
    let shown = truncate_to(&call.target, budget, trunc_cut_for(&call.name));

    // Padded to `NAME_COLUMNS` *display* columns, not characters: a wide-char
    // tool name would otherwise push the marker and target past the budget.
    let name = pad_to_columns(&name_field(&call.name), NAME_COLUMNS);
    // Cancellation outranks failure here too, matching the marker: an Esc is not
    // a failed call, and the name is the row's other color signal.
    let name_color = theme.tool_header_color(
        &call.name,
        call.has_error && !call.cancelled,
        call.cancelled,
    );
    let mut spans = vec![
        Span::styled("▸ ", theme.text_dim_style()),
        Span::styled(name, Style::default().fg(name_color)),
        Span::styled(marker.to_string(), marker_style),
        Span::styled(" ", Style::default()),
        Span::styled(shown.clone(), target_style),
    ];
    if let Some(outcome) = &call.outcome
        && !outcome.is_empty()
    {
        // On a body too narrow for prefix + target + token, the token is dropped
        // rather than allowed to push the row past `body_width` — a wrapped row
        // breaks the card's fixed geometry, and the target is the more useful half.
        let used = ROW_PREFIX_COLUMNS + shown.width() + outcome.width();
        if used <= body_width {
            spans.push(Span::styled(
                format!("{}{outcome}", " ".repeat(body_width - used)),
                theme.tool_meta_style(),
            ));
        }
    }
    Line::from(spans)
}

/// Build one reasoning row: the token count, no reasoning text.
fn reasoning_row(
    text: &str,
    theme: &Theme,
    est: &TokenEstimator,
    body_width: usize,
) -> Line<'static> {
    let head = "▸ thinking";
    let count = format!("{} tokens", format_tokens(est.estimate_tokens(text)));
    // Same clamp as `tool_row`: on a body narrower than the row, the count is
    // dropped so the row cannot wrap.
    let body = if head.width() + OUTCOME_GAP + count.width() <= body_width {
        format!(
            "{head}{}{count}",
            " ".repeat(body_width - head.width() - count.width())
        )
    } else {
        truncate_to(head, body_width, TruncCut::Tail)
    };
    Line::from(Span::styled(body, theme.italic_style()))
}

/// Format a token count for compact display (`161.3k`, `128.0k`, `500`).
///
/// Thin alias over [`crate::tui::status_bar::format_k`] so the subagent card's
/// context window and its reasoning rows cannot drift from the status bar's.
#[must_use]
pub(crate) fn format_tokens(value: u32) -> String {
    crate::tui::status_bar::format_k(value)
}

/// The tool name trimmed to [`NAME_COLUMNS`] display columns.
///
/// Tool names come from the model, so a non-ASCII one must not push the marker
/// and outcome columns right of where [`ROW_PREFIX_COLUMNS`] promises.
///
/// The cut is grown with [`UnicodeWidthStr::width`] — the measure
/// [`pad_to_columns`] pads by — so the field always comes back at or under the
/// limit and the padding is exact. Names are short, so the rescan is free.
#[must_use]
fn name_field(name: &str) -> String {
    let mut end = 0usize;
    for (idx, ch) in name.char_indices() {
        let next = idx + ch.len_utf8();
        if name[..next].width() > NAME_COLUMNS {
            break;
        }
        end = next;
    }
    name[..end].to_string()
}

/// Pad `s` with spaces until it occupies exactly `columns` display columns.
///
/// `format!("{:<n$}", s)` pads by *character* count, which over- or under-shoots
/// for wide or zero-width characters. Returns `s` unchanged when it is already
/// at or past the target.
#[must_use]
fn pad_to_columns(s: &str, columns: usize) -> String {
    let used = s.width();
    if used >= columns {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + columns - used);
    out.push_str(s);
    out.extend(std::iter::repeat_n(' ', columns - used));
    out
}

/// The `Widget` impl is not used directly (the card renders via
/// `render_into`), but kept for API symmetry with `FilledHeaderBar`.
impl Widget for SubagentToolCall {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.render_into(area, buf, &Theme::gh_dark(), &TokenEstimator::default());
    }
}
