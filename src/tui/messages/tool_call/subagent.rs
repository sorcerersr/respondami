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
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthChar;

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

/// The subagent's current inner activity (drives the card's bottom bar).
///
/// Only meaningful while `status == Running`; once the run ends the bottom
/// bar shows the static terminal state instead. Updated by the `Subagent{inner}`
/// event handler from the child's `Token`/`Reasoning`/`ToolCallStart`/`ToolCallDone`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubagentActivity {
    /// The child is streaming a model response (or thinking).
    #[default]
    Streaming,
    /// A child tool call is executing.
    ToolExec,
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
    /// The child's current inner activity (drives the bottom bar while running).
    pub activity: SubagentActivity,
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
            activity: SubagentActivity::Streaming,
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
            let mut spans = vec![
                Span::styled("  ▸ ", theme.text_dim_style()),
                Span::styled(
                    format!("{:<10}", call.name),
                    Style::default().fg(theme.tool_header_color(&call.name, call.has_error, false)),
                ),
                Span::styled(call.target.clone(), target_style),
            ];
            // Right-align the marker at a fixed offset (best effort).
            let used = 4 + 10 + call.target.chars().count();
            let pad = 52usize.saturating_sub(used);
            spans.push(Span::styled(" ".repeat(pad), Style::default()));
            spans.push(Span::styled(marker.to_string(), marker_style));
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

        // Fixed size: pad with empty lines so the card is always 20 content lines.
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

    /// The bottom bar: label spans + fill color for the current state.
    ///
    /// While running, the bar shows the child's inner activity with the sweep
    /// animation (`◐ Streaming ◐` blue / `◆ Tool Exec ◆` orange). Once the run
    /// has ended it shows a static terminal state (`● done ●` purple, `●
    /// cancelled ●` orange, `● error ●` red). The sweep position is clamped to
    /// the label's length so it never overflows.
    #[must_use]
    pub fn bottom_bar(&self, sweep_pos: usize, theme: &Theme) -> (Vec<Span<'static>>, Color) {
        match self.status {
            SubagentStatus::Running => match self.activity {
                SubagentActivity::Streaming => {
                    let label = "◐ Streaming ◐";
                    let spans = Self::sweep_label(label, sweep_pos, theme.blue);
                    (spans, theme.blue)
                }
                SubagentActivity::ToolExec => {
                    let label = "◆ Tool Exec ◆";
                    let spans = Self::sweep_label(label, sweep_pos, theme.orange);
                    (spans, theme.orange)
                }
            },
            SubagentStatus::Done => (Self::static_label("● done ●"), theme.purple),
            SubagentStatus::Cancelled => (Self::static_label("● cancelled ●"), theme.orange),
            SubagentStatus::Error => (Self::static_label("● error ●"), theme.red),
        }
    }

    /// Render a label with the sweep animation. The bar's fill is the state
    /// color, so the label is white (for contrast, matching the header +
    /// terminal bars); the sweep char is bold white and the two adjacent chars
    /// are the fill color (a visible "gap" that marks the sweep position).
    /// `sweep_pos` is clamped to the label length.
    fn sweep_label(label: &str, sweep_pos: usize, color: Color) -> Vec<Span<'static>> {
        let chars: Vec<char> = label.chars().collect();
        let len = chars.len().max(1);
        let pos = sweep_pos.min(len - 1);
        chars
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let style = if i == pos {
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(ratatui::style::Modifier::BOLD)
                } else {
                    let dist = i.abs_diff(pos);
                    let fg = match dist {
                        1 => color, // the fill color: a visible gap
                        _ => Color::White,
                    };
                    Style::default().fg(fg)
                };
                Span::styled(c.to_string(), style)
            })
            .collect()
    }

    /// Render a label as static spans (no sweep) in white (the bar's fill is the
    /// state color, so the text stays white for contrast, matching the header).
    fn static_label(label: &str) -> Vec<Span<'static>> {
        label
            .chars()
            .map(|c| Span::styled(c.to_string(), Style::default().fg(Color::White)))
            .collect()
    }

    /// Render the card into the buffer.
    pub fn render_into(&self, area: Rect, buf: &mut Buffer, theme: &Theme, sweep_pos: usize) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let collapsed = !self.expanded;
        let content = if collapsed {
            self.collapsed_lines(theme)
        } else {
            self.content_lines(theme)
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

        // Bottom activity bar: overwrite the last row (the bottom border) with a
        // filled bar showing the child's inner activity (running) or the static
        // terminal state (finished). Only when expanded — a collapsed card keeps
        // its plain bottom border. Mirrors the header's top-row fill (wide-char +
        // control-char safe, buffer-bottom guarded). No height change: the bar
        // reuses the border row.
        if !collapsed {
            let width = area.width as usize;
            let bottom_y = area.y + area.height - 1;
            // Guard: the manual fill below writes to the absolute row `bottom_y`,
            // which may be at/beyond the buffer bottom for clipped layouts. The
            // header fill above already bailed if `area.y` was out of bounds, so
            // this only needs to guard the (lower) bottom row.
            if bottom_y >= buf.area().y + buf.area().height {
                return;
            }
            let (spans, fill) = self.bottom_bar(sweep_pos, theme);
            // Fill the bottom row with the bar's background color.
            for x in 0..width {
                let mut cell = ratatui::buffer::Cell::default();
                cell.set_symbol(" ");
                cell.set_style(Style::default().bg(fill));
                buf[((area.x + x as u16), bottom_y)] = cell;
            }
            // Write the label starting from column 1 (inside the left border),
            // preserving each span's fg/bold (the sweep char is bold white, the
            // gap chars are the fill color) and tracking display width so wide
            // chars don't clobber neighbors and replacing control chars with
            // spaces. The bg is always the fill color (the spans carry only
            // fg/bold).
            let mut col = 1;
            for span in &spans {
                for c in span.content.chars() {
                    let ch = if c == '\n' || c == '\r' { ' ' } else { c };
                    let ch_width = ch.width().unwrap_or(1);
                    if col + ch_width - 1 < width {
                        let mut cell = ratatui::buffer::Cell::default();
                        cell.set_symbol(ch.to_string().as_str());
                        cell.set_style(span.style.bg(fill));
                        buf[((area.x + col as u16), bottom_y)] = cell;
                    }
                    col += ch_width;
                }
            }
        }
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
        self.render_into(area, buf, &Theme::gh_dark(), 0);
    }
}
