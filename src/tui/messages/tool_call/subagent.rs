//! Subagent card — the `agent` tool call's nested transcript display.
//!
//! A `ToolCallVariant::Subagent` message: a pinned status bar
//! (`agent · <name>` + status + context %) with a nested transcript body
//! (task, indented tool-call rows, streamed text). Collapsed by default
//! once finished; the status bar always stays visible.
//!
//! Rust guideline compliant 2026-10-26

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use ratatui_widgets::FilledHeaderBar;

use crate::tui::theme::Theme;

/// The subagent card is taller than the other tool cards: 17 lines total
/// (2 header + 15 content), so the live transcript has more room.
const SUBAGENT_MAX_CONTENT_LINES: usize = 15;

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
    /// Tool name (`read`, `bash`, `write`, `edit`, `activate_skill`).
    pub name: String,
    /// Human-readable target (path, command, skill name).
    pub target: String,
    /// `true` while the call is executing.
    pub pending: bool,
    /// `true` when the call failed.
    pub has_error: bool,
}

impl NestedToolCall {
    /// Build a nested row from a tool name and its args.
    #[must_use]
    pub fn from_args(name: &str, args: &serde_json::Value) -> Self {
        let target = match name {
            "bash" => args
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            "read" | "write" | "edit" => args
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            "activate_skill" => args
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            _ => "unknown".to_string(),
        };
        Self {
            name: name.to_string(),
            target,
            pending: true,
            has_error: false,
        }
    }
}

/// A subagent card: pinned status bar + nested transcript body.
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
    /// The subagent's tool calls, in order.
    pub nested_tool_calls: Vec<NestedToolCall>,
    /// The subagent's streamed text (final answer; partial while running).
    pub text: String,
    /// Whether the transcript body is expanded.
    pub expanded: bool,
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
            nested_tool_calls: Vec::new(),
            text: String::new(),
            expanded: true,
        }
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
        let window = format_window(self.context_window);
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

    /// The status bar color: red on error, orange on cancel, purple otherwise.
    #[must_use]
    pub fn header_color(&self, theme: &Theme) -> ratatui::style::Color {
        match self.status {
            SubagentStatus::Error => theme.red,
            SubagentStatus::Cancelled => theme.orange,
            _ => theme.purple,
        }
    }

    /// Whether the transcript body is currently visible.
    #[must_use]
    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    /// The content lines of the transcript body (task, then the
    /// nested rows + streamed text). The live view follows the tail:
    /// the entire content (task + body) is bottom-followed, so the task
    /// scrolls out of the top as the body grows and the newest work is
    /// always visible.
    #[must_use]
    pub fn content_lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        // Task lines (dimmed, indented) — scrolls away as the body grows.
        let mut lines: Vec<Line<'static>> = self
            .task
            .lines()
            .map(|line| {
                Line::from(Span::styled(
                    format!("  {line}"),
                    theme.text_dim_style(),
                ))
            })
            .collect();
        lines.push(Line::from(""));

        // Transcript: nested tool-call rows, then the streamed text.
        for call in &self.nested_tool_calls {
            let marker = if call.pending {
                "⋯"
            } else if call.has_error {
                "✗"
            } else {
                "✓"
            };
            let marker_style = if call.has_error {
                theme.error_style()
            } else if call.pending {
                theme.tool_meta_style()
            } else {
                theme.success_style()
            };
            let target_style = if call.has_error {
                theme.tool_error_content_style()
            } else {
                theme.tool_content_style()
            };
            let spans = vec![
                Span::styled("  ▸ ", theme.text_dim_style()),
                Span::styled(
                    format!(
                        "{:<10}",
                        call.name.chars().take(10).collect::<String>()
                    ),
                    Style::default().fg(theme.tool_header_color(&call.name, call.has_error, false)),
                ),
                Span::styled(marker.to_string(), marker_style),
                Span::styled(" ", Style::default()),
                Span::styled(call.target.clone(), target_style),
            ];
            lines.push(Line::from(spans));
        }
        if !self.nested_tool_calls.is_empty() {
            lines.push(Line::from(""));
        }
        for line in self.text.lines() {
            lines.push(Line::from(Span::styled(
                format!("  {line}"),
                theme.tool_content_style(),
            )));
        }

        // Bottom-follow: keep the newest lines; the task scrolls off the top.
        // The marker replaces one content line, so the card is always exactly
        // SUBAGENT_MAX_CONTENT_LINES lines tall.
        let mut result: Vec<Line<'static>> = if lines.len() > SUBAGENT_MAX_CONTENT_LINES {
            let above = lines.len() - (SUBAGENT_MAX_CONTENT_LINES - 1);
            let mut r = Vec::with_capacity(SUBAGENT_MAX_CONTENT_LINES);
            r.push(Line::from(Span::styled(
                format!("  ... ({above} lines above)"),
                theme.tool_truncated_style(),
            )));
            r.extend(lines[lines.len() - (SUBAGENT_MAX_CONTENT_LINES - 1)..].to_vec());
            r
        } else {
            lines
        };

        // Fixed size: pad with empty lines so the card is always
        // SUBAGENT_MAX_CONTENT_LINES lines tall.
        while result.len() < SUBAGENT_MAX_CONTENT_LINES {
            result.push(Line::from(""));
        }
        result
    }

    /// The collapsed body: the final result (tail-truncated).
    #[must_use]
    pub fn collapsed_lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        let text = self
            .result
            .as_deref()
            .filter(|r| !r.trim().is_empty())
            .unwrap_or(if self.status == SubagentStatus::Running {
                "⋯ subagent working"
            } else {
                "(no output)"
            });
        let text_lines: Vec<String> = text.lines().map(std::string::ToString::to_string).collect();
        let total = text_lines.len();
        let mut lines: Vec<Line<'static>> = Vec::new();
        if total > SUBAGENT_MAX_CONTENT_LINES {
            let above = total - SUBAGENT_MAX_CONTENT_LINES;
            lines.push(Line::from(Span::styled(
                format!("... ({above} lines above)"),
                theme.tool_truncated_style(),
            )));
            for line in &text_lines[total - SUBAGENT_MAX_CONTENT_LINES..] {
                lines.push(Line::from(Span::styled(
                    line.clone(),
                    theme.tool_content_style(),
                )));
            }
        } else {
            for line in &text_lines {
                lines.push(Line::from(Span::styled(
                    line.clone(),
                    theme.tool_content_style(),
                )));
            }
        }
        lines
    }

    /// Render the card into the buffer.
    pub fn render_into(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let content = if self.expanded {
            self.content_lines(theme)
        } else {
            self.collapsed_lines(theme)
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

/// Format a context window size for the status bar (`161.3k`, `128k`, `500`).
fn format_window(window: u32) -> String {
    if window >= 1000 {
        format!("{:.1}k", window as f64 / 1000.0)
    } else {
        window.to_string()
    }
}

/// The `Widget` impl is not used directly (the card renders via
/// `render_into`), but kept for API symmetry with `FilledHeaderBar`.
impl Widget for SubagentToolCall {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.render_into(area, buf, &Theme::gh_dark());
    }
}
