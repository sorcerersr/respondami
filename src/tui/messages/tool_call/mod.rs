//! Tool call message rendering for the chat viewport.
//!
//! Defines `ToolCallMessage`, `ToolCallVariant`, and per-tool call types
//! (Bash, Read, Write, Edit, Unknown) with `FilledHeaderBar` rendering.
//!
//! Rust guideline compliant 2026-02-21

use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::agent::token_estimation::TokenEstimator;
use crate::tui::theme::Theme;
use ratatui_md::HeightAware;
use ratatui_widgets::FilledHeaderBar;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

mod bash;
mod edit;
mod read;
mod subagent;
mod unknown;
mod write;

use read::{read_observed_range, read_range_from_args, read_range_meta};

#[cfg(test)]
mod mod_tests;
#[cfg(test)]
mod read_tests;
#[cfg(test)]
mod subagent_render_tests;
#[cfg(test)]
mod subagent_tests;
#[cfg(test)]
mod truncation_tests;

#[doc(inline)]
pub use bash::BashToolCall;
#[doc(inline)]
pub use edit::EditToolCall;
#[doc(inline)]
pub use read::ReadToolCall;
#[doc(inline)]
pub use subagent::{NestedToolCall, SubagentStatus, SubagentToolCall, TranscriptEntry};
#[doc(inline)]
pub use unknown::UnknownToolCall;
#[doc(inline)]
pub use write::WriteToolCall;

/// Maximum number of content lines to show before truncating.
pub const MAX_CONTENT_LINES: usize = 10;

/// The marker a truncated header or target carries.
const ELLIPSIS: char = '…';

/// Which end of a target is **cut** when it does not fit its column budget.
///
/// The variants name the removed end, matching the helpers they dispatch to:
/// `TruncCut::Head` → [`head_truncate`], `TruncCut::Tail` → [`tail_truncate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TruncCut {
    /// Cut the head, keep the tail (`…tail`) — for paths, where the filename matters most.
    Head,
    /// Cut the tail, keep the head (`head…`) — for commands, where the leading verb matters.
    Tail,
}

/// The cut for a tool's target: paths lose their head (the filename matters),
/// everything else loses its tail (the leading verb does).
#[must_use]
pub(crate) fn trunc_cut_for(tool_name: &str) -> TruncCut {
    if matches!(tool_name, "read" | "write" | "edit" | "ls") {
        TruncCut::Head
    } else {
        TruncCut::Tail
    }
}

/// Truncate `s` to at most `budget` display columns, keeping its **tail**.
///
/// Prefixes a `…` and cuts on a `/` boundary when one falls inside the
/// budget, so a path segment is never split mid-name; with no `/` available it
/// falls back to a raw character cut. Returns `s` unchanged when it already
/// fits, and the empty string when `budget` is 0.
///
/// The cut is measured with [`UnicodeWidthStr::width`] — the same measure the
/// budget is stated in. A sum of per-character widths disagrees with it in both
/// directions: an emoji plus a variation selector is *wider* as a string than as
/// chars (`❤️` is 2 columns, not 1 + 0), which would overflow the budget, while
/// a ZWJ sequence is *narrower* (a family emoji is 2 columns, not 6), which would
/// waste it. Keycap sequences happen to agree either way.
#[must_use]
pub(crate) fn head_truncate(s: &str, budget: usize) -> String {
    if s.width() <= budget {
        return s.to_string();
    }
    if budget == 0 {
        return String::new();
    }
    let room = budget.saturating_sub(ELLIPSIS.width().unwrap_or(1));
    let mut start = s.len();
    let mut acc = 0usize;
    for (idx, ch) in s.char_indices().rev() {
        let w = ch.width().unwrap_or(1);
        if acc + w > room {
            break;
        }
        acc += w;
        start = idx;
    }
    // Re-measure the kept tail and drop leading characters until it truly fits:
    // the per-char sum can *under*-count a grapheme cluster.
    while start < s.len() && s[start..].width() > room {
        let Some(ch) = s[start..].chars().next() else {
            break;
        };
        start += ch.len_utf8();
    }
    let tail = &s[start..];
    // Prefer a `/` boundary: dropping the leading partial segment costs a few
    // columns but keeps every surviving name intact.
    let cut = match tail.find('/') {
        Some(pos) if pos + 1 < tail.len() => &tail[pos + 1..],
        _ => tail,
    };
    format!("{ELLIPSIS}{cut}")
}

/// Truncate `s` to at most `budget` display columns, keeping its **head**.
///
/// Suffixes a `…`. Returns `s` unchanged when it already fits, and the empty
/// string when `budget` is 0.
///
/// Measured with [`UnicodeWidthStr::width`], as in [`head_truncate`]: the budget
/// and the cut have to come from the same measure or the contract does not hold.
#[must_use]
pub(crate) fn tail_truncate(s: &str, budget: usize) -> String {
    if s.width() <= budget {
        return s.to_string();
    }
    if budget == 0 {
        return String::new();
    }
    let room = budget.saturating_sub(ELLIPSIS.width().unwrap_or(1));
    let mut end = 0usize;
    let mut acc = 0usize;
    for (idx, ch) in s.char_indices() {
        let w = ch.width().unwrap_or(1);
        if acc + w > room {
            break;
        }
        acc += w;
        end = idx + ch.len_utf8();
    }
    // Re-measure and back off while the candidate is still too wide, for the
    // same under-counting reason as in `head_truncate`.
    while end > 0 && s[..end].width() > room {
        end = s[..end].char_indices().next_back().map_or(0, |(i, _)| i);
    }
    format!("{}{ELLIPSIS}", &s[..end])
}

/// Compose a tool-card header that fits `width` display columns.
///
/// `prefix` and `suffix` are kept verbatim; `target` absorbs whatever is left,
/// cut per `cut`. `FilledHeaderBar` drops overflowing characters silently, so
/// the cut has to happen here, before the string is built. The suffix is
/// dropped before the target is truncated: a range that cannot fit is
/// meaningless, a truncated path still is.
#[must_use]
pub(crate) fn compose_header(
    prefix: &str,
    target: &str,
    suffix: &str,
    width: usize,
    cut: TruncCut,
) -> String {
    // The widget writes header text starting at column 1 (inside the border).
    let usable = width.saturating_sub(1);
    if usable == 0 {
        return String::new();
    }
    let prefix_w = prefix.width();
    if prefix_w + target.width() + suffix.width() <= usable {
        return format!("{prefix}{target}{suffix}");
    }
    let keep_suffix = prefix_w + suffix.width() <= usable;
    let suffix_w = usize::from(keep_suffix) * suffix.width();
    let budget = usable.saturating_sub(prefix_w).saturating_sub(suffix_w);
    let shown = match cut {
        TruncCut::Head => head_truncate(target, budget),
        TruncCut::Tail => tail_truncate(target, budget),
    };
    let mut out = String::with_capacity(prefix.len() + shown.len() + suffix.len());
    out.push_str(prefix);
    out.push_str(&shown);
    if keep_suffix {
        out.push_str(suffix);
    }
    out
}

/// Truncate `s` to at most `budget` display columns, cutting the end selected
/// by `cut`.
#[must_use]
pub(crate) fn truncate_to(s: &str, budget: usize, cut: TruncCut) -> String {
    match cut {
        TruncCut::Head => head_truncate(s, budget),
        TruncCut::Tail => tail_truncate(s, budget),
    }
}

/// Duration of the stretch animation for new tool calls.
pub const ANIMATION_DURATION: Duration = Duration::from_millis(400);

/// A tool call result message.
#[derive(Debug, Clone)]
pub struct ToolCallMessage {
    pub variant: ToolCallVariant,
}

/// Specific tool call type with parsed, strongly-typed data.
#[derive(Debug, Clone)]
pub enum ToolCallVariant {
    /// Tool call is executing — show pending indicator + streamed output.
    Pending {
        tool_name: String,
        tool_args: serde_json::Value,
        output: String,
        animation_start: Option<Instant>,
        effect_added: bool,
    },
    Read(ReadToolCall),
    Write(WriteToolCall),
    Edit(EditToolCall),
    Bash(BashToolCall),
    Unknown(UnknownToolCall),
    /// A subagent run (the `agent` tool): pinned status bar + nested
    /// transcript, streamed live from the child agent loop.
    Subagent(SubagentToolCall),
}

/// Build content lines for a non-pending tool call.
///
/// When content ≤ `MAX_CONTENT_LINES`: all content lines + meta line (if any).
/// When content > `MAX_CONTENT_LINES` and expanded: summary line + last 10 lines + meta line.
/// When content > `MAX_CONTENT_LINES` and not expanded: returns None, caller uses `FilledHeaderBar::collapsed(true)`.
fn build_content_lines(
    content_lines: &[String],
    has_error: bool,
    expanded: bool,
    meta: Option<String>,
    theme: &Theme,
) -> Option<Vec<Line<'static>>> {
    // Error: always show all lines (no truncation)
    if has_error {
        let mut lines: Vec<Line<'static>> = content_lines
            .iter()
            .map(|line| Line::from(Span::styled(line.clone(), theme.tool_error_content_style())))
            .collect();
        if let Some(meta) = meta {
            lines.push(Line::from(Span::styled(meta, theme.tool_meta_style())));
        }
        return Some(lines);
    }

    if content_lines.is_empty() {
        let mut lines = vec![Line::from(Span::styled(
            "(no output)".to_string(),
            theme.tool_meta_style(),
        ))];
        if let Some(meta) = meta {
            lines.push(Line::from(Span::styled(meta, theme.tool_meta_style())));
        }
        return Some(lines);
    }

    let total = content_lines.len();
    if total <= MAX_CONTENT_LINES {
        // Fits within limit: show all lines + meta
        let mut lines: Vec<Line<'static>> = content_lines
            .iter()
            .map(|line| Line::from(Span::styled(line.clone(), theme.tool_content_style())))
            .collect();
        if let Some(meta) = meta {
            lines.push(Line::from(Span::styled(meta, theme.tool_meta_style())));
        }
        Some(lines)
    } else if expanded {
        // Expanded: show tail view (summary + last N lines) + meta
        let above = total - MAX_CONTENT_LINES;
        let mut lines: Vec<Line<'static>> = vec![Line::from(Span::styled(
            format!("... ({above} lines above)"),
            theme.tool_truncated_style(),
        ))];
        let start = total - MAX_CONTENT_LINES;
        for line in &content_lines[start..] {
            lines.push(Line::from(Span::styled(
                line.clone(),
                theme.tool_content_style(),
            )));
        }
        if let Some(meta) = meta {
            lines.push(Line::from(Span::styled(meta, theme.tool_meta_style())));
        }
        Some(lines)
    } else {
        // Collapsed: caller will use FilledHeaderBar::collapsed(true)
        None
    }
}

/// Build content lines for a pending tool call.
fn build_pending_content_lines(output: &str, theme: &Theme) -> Vec<Line<'static>> {
    let output_lines: Vec<String> = output
        .lines()
        .map(std::string::ToString::to_string)
        .collect();
    if output_lines.is_empty() {
        return vec![Line::from(Span::styled(
            "⋯ executing".to_string(),
            theme.tool_meta_style(),
        ))];
    }

    let total = output_lines.len();
    let mut lines = Vec::new();

    if total > MAX_CONTENT_LINES {
        let above = total - MAX_CONTENT_LINES;
        lines.push(Line::from(Span::styled(
            format!("... ({above} lines above)"),
            theme.tool_truncated_style(),
        )));
        let start = total - MAX_CONTENT_LINES;
        for line in &output_lines[start..] {
            lines.push(Line::from(Span::styled(
                line.clone(),
                theme.tool_content_style(),
            )));
        }
    } else {
        for line in &output_lines {
            lines.push(Line::from(Span::styled(
                line.clone(),
                theme.tool_content_style(),
            )));
        }
    }

    lines.push(Line::from(Span::styled(
        "⋯ executing".to_string(),
        theme.tool_meta_style(),
    )));
    lines
}

impl HeightAware for ToolCallMessage {
    // `_theme` is intentionally unused: the height is theme-independent (it depends
    // only on text width via `FilledHeaderBar::height`), so the concrete
    // `Theme::gh_dark()` is constructed purely for styling the content lines.
    fn height(&self, width: usize, _theme: &dyn ratatui_md::MdTheme) -> usize {
        if width == 0 {
            return 4;
        }

        // Subagent card: height is computed from the card's own body lines
        // (the status bar is always visible). The live body is capped at
        // SUBAGENT_MAX_CONTENT_LINES; the finished body is the whole result.
        //
        // The gate mirrors `render_into` exactly (`has_final_result`, not
        // `status`), so the cached height always matches what gets drawn.
        //
        // The estimator only affects the *text* of a reasoning row, never its
        // line count, so the cold-start default is enough here.
        if let ToolCallVariant::Subagent(msg) = &self.variant {
            let theme = Theme::gh_dark();
            let content = if msg.has_final_result() {
                msg.final_lines(&theme)
            } else {
                msg.content_lines(&theme, &TokenEstimator::default(), width)
            };
            let header = msg.header_text();
            let widget = FilledHeaderBar::new(&header).content(content);
            return widget.height(width);
        }

        // Pending tool calls
        if let ToolCallVariant::Pending { output, .. } = &self.variant {
            let content_lines = build_pending_content_lines(output, &Theme::gh_dark());
            let widget = FilledHeaderBar::new("pending").content(content_lines);
            return widget.height(width);
        }

        // Non-pending variants
        let (content_lines, has_error, cancelled, expanded, meta) = match &self.variant {
            ToolCallVariant::Read(msg) => (
                msg.content_lines(),
                msg.has_error,
                msg.cancelled,
                msg.is_expanded(),
                None,
            ),
            ToolCallVariant::Write(msg) => (
                msg.content_lines(),
                msg.has_error,
                msg.cancelled,
                msg.is_expanded(),
                Some(format!("({} bytes)", msg.content.len())),
            ),
            ToolCallVariant::Edit(msg) => (
                msg.content_lines(),
                msg.has_error,
                msg.cancelled,
                msg.is_expanded(),
                Some(format!("({} edit(s))", msg.edits.len())),
            ),
            ToolCallVariant::Bash(msg) => (
                msg.content_lines(),
                msg.has_error,
                msg.cancelled,
                msg.is_expanded(),
                // Review M-23: assume the rtk meta line is present when an
                // original command was recorded. `render_into` only shows it
                // when `rtk_active` is false, but over-reserving one row is
                // safe (never clips) while under-reserving clips the last row.
                msg.rtk_original
                    .as_ref()
                    .map(|_| format!("(→ {})", msg.command)),
            ),
            ToolCallVariant::Unknown(msg) => (
                msg.content_lines(),
                msg.has_error,
                msg.cancelled,
                msg.is_expanded(),
                None,
            ),
            ToolCallVariant::Subagent(_) => unreachable!("subagent handled above"),
            ToolCallVariant::Pending { .. } => unreachable!(),
        };

        let theme = Theme::gh_dark();
        let content = build_content_lines(&content_lines, has_error, expanded, meta, &theme);
        let collapsed = content.is_none();
        let content_lines_for_height = content.unwrap_or_default();

        let header_text = if cancelled {
            "⚠ cancelled".to_string()
        } else {
            "tool".to_string()
        };

        let widget = FilledHeaderBar::new(&header_text)
            .content(content_lines_for_height)
            .collapsed(collapsed);
        widget.height(width)
    }
}

impl ToolCallMessage {
    pub fn render_into(
        &self,
        area: Rect,
        buf: &mut Buffer,
        theme: &Theme,
        rtk_active: bool,
        est: &TokenEstimator,
    ) {
        if area.width == 0 || area.height == 0 {
            return;
        }

        // Subagent card: pinned status bar + nested transcript.
        if let ToolCallVariant::Subagent(msg) = &self.variant {
            msg.render_into(area, buf, theme, est);
            return;
        }

        // Pending variant
        if let ToolCallVariant::Pending {
            tool_name,
            tool_args,
            output,
            ..
        } = &self.variant
        {
            let raw_target = Self::extract_pending_target(tool_name, tool_args);
            let target = if tool_name == "bash" && rtk_active {
                if raw_target.starts_with("rtk") || raw_target.starts_with("rtk ") {
                    raw_target
                } else {
                    format!("rtk {raw_target}")
                }
            } else {
                raw_target
            };

            let header_text = compose_header(
                &tool_header_prefix(tool_name, !target.is_empty(), false),
                &target,
                &pending_header_suffix(tool_name, tool_args),
                area.width as usize,
                trunc_cut_for(tool_name),
            );
            let content_lines = build_pending_content_lines(output, theme);
            let widget = FilledHeaderBar::new(&header_text)
                .header_color(theme.tool_header_color(tool_name, false, false))
                .border_color(theme.tool_header_color(tool_name, false, false))
                .content(content_lines)
                .content_bg(theme.bg)
                .content_fg(theme.text)
                .collapsed(false);

            widget.render_into(area, buf);
            return;
        }

        // Non-pending variants
        let (tool_name, target, meta, has_error, cancelled, _expanded) = match &self.variant {
            ToolCallVariant::Read(msg) => (
                "read",
                msg.path.clone(),
                None,
                msg.has_error,
                msg.cancelled,
                msg.is_expanded(),
            ),
            ToolCallVariant::Write(msg) => (
                "write",
                msg.path.clone(),
                Some(format!("({} bytes)", msg.content.len())),
                msg.has_error,
                msg.cancelled,
                msg.is_expanded(),
            ),
            ToolCallVariant::Edit(msg) => (
                "edit",
                msg.path.clone(),
                Some(format!("({} edit(s))", msg.edits.len())),
                msg.has_error,
                msg.cancelled,
                msg.is_expanded(),
            ),
            ToolCallVariant::Bash(msg) => {
                let (target, meta) = if rtk_active {
                    let display =
                        if msg.command.starts_with("rtk") || msg.command.starts_with("rtk ") {
                            msg.command.clone()
                        } else {
                            format!("rtk {}", msg.command)
                        };
                    (display, None)
                } else if let Some(ref original) = msg.rtk_original {
                    (original.clone(), Some(format!("(→ {})", msg.command)))
                } else {
                    (msg.command.clone(), None)
                };
                (
                    "bash",
                    target,
                    meta,
                    msg.has_error,
                    msg.cancelled,
                    msg.is_expanded(),
                )
            }
            ToolCallVariant::Unknown(msg) => {
                let name = msg.tool_name.as_str();
                (
                    name,
                    String::new(),
                    None,
                    msg.has_error,
                    msg.cancelled,
                    msg.is_expanded(),
                )
            }
            ToolCallVariant::Subagent(_) => unreachable!("subagent handled above"),
            ToolCallVariant::Pending { .. } => unreachable!(),
        };

        let (content_lines, expanded) = match &self.variant {
            ToolCallVariant::Read(msg) => (msg.content_lines(), msg.is_expanded()),
            ToolCallVariant::Write(msg) => (msg.content_lines(), msg.is_expanded()),
            ToolCallVariant::Edit(msg) => (msg.content_lines(), msg.is_expanded()),
            ToolCallVariant::Bash(msg) => (msg.content_lines(), msg.is_expanded()),
            ToolCallVariant::Unknown(msg) => (msg.content_lines(), msg.is_expanded()),
            ToolCallVariant::Subagent(_) => unreachable!("subagent handled above"),
            ToolCallVariant::Pending { .. } => unreachable!(),
        };

        let prefix = tool_header_prefix(tool_name, !target.is_empty(), cancelled);
        let (suffix, cut) = match &self.variant {
            ToolCallVariant::Read(msg) => (
                // The result's own header is authoritative: `read` caps at 2000
                // lines / 50 KB, so the requested range can overstate what was
                // served. Fall back to the request when the result carries no
                // `Showing lines` header.
                read_observed_range(&msg.content)
                    .or_else(|| read_range_meta(msg.offset, msg.limit))
                    .unwrap_or_default(),
                trunc_cut_for(tool_name),
            ),
            _ => (String::new(), trunc_cut_for(tool_name)),
        };
        let header_text = compose_header(&prefix, &target, &suffix, area.width as usize, cut);
        let header_color = theme.tool_header_color(tool_name, has_error, cancelled);

        let content = build_content_lines(&content_lines, has_error, expanded, meta, theme);
        let collapsed = content.is_none();

        let widget = FilledHeaderBar::new(&header_text)
            .header_color(header_color)
            .border_color(header_color)
            .content(content.unwrap_or_default())
            .collapsed(collapsed)
            .content_bg(theme.bg)
            .content_fg(theme.text);

        widget.render_into(area, buf);
    }

    /// Extract a human-readable target from pending tool args.
    ///
    /// For `bash` → command, for `read`/`write`/`edit` → path,
    /// for `grep`/`find` → pattern, for `ls` → path. The search tools
    /// fall back to `""` (bare header name) when their argument is absent,
    /// unlike the file/command tools, which fall back to `"unknown"`.
    fn extract_pending_target(tool_name: &str, tool_args: &serde_json::Value) -> String {
        match tool_name {
            "bash" => tool_args
                .get("command")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string(),
            "read" | "write" | "edit" => tool_args
                .get("path")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string(),
            "grep" | "find" => tool_args
                .get("pattern")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or_default()
                .to_string(),
            "ls" => tool_args
                .get("path")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or_default()
                .to_string(),
            _ => String::new(),
        }
    }
}

/// Header prefix for a tool card: `<name>: ` when a target follows, the bare
/// `<name>` when it does not, with the cancelled marker leading either form.
#[must_use]
fn tool_header_prefix(tool_name: &str, has_target: bool, cancelled: bool) -> String {
    let marker = if cancelled { "⚠ cancelled: " } else { "" };
    if has_target {
        format!("{marker}{tool_name}: ")
    } else {
        format!("{marker}{tool_name}")
    }
}

/// The range suffix for a pending `read` card, so the range appears at call
/// start rather than only on completion.
#[must_use]
fn pending_header_suffix(tool_name: &str, tool_args: &serde_json::Value) -> String {
    if tool_name == "read" {
        read_range_from_args(tool_args).unwrap_or_default()
    } else {
        String::new()
    }
}

// Trait for tool call variants to provide content info
pub trait ToolCallRender {
    fn content_lines(&self) -> Vec<String>;
    fn is_expanded(&self) -> bool;
}

/// Read the card's header row (row 0 of the buffer) as a string.
/// Shared by the `tool_call` test modules.
#[cfg(test)]
fn header_row(msg: &ToolCallMessage, width: u16) -> String {
    let area = Rect::new(0, 0, width, 6);
    let mut buf = Buffer::empty(area);
    msg.render_into(
        area,
        &mut buf,
        &Theme::gh_dark(),
        false,
        &TokenEstimator::heuristic(),
    );
    (0..width).map(|x| buf[(x, 0)].symbol()).collect()
}

/// Build a `ToolCallVariant` from tool name, result, and args.
/// This is a standalone function that can be used without an `App`.
#[must_use]
pub fn build_tool_call_variant(
    tool_name: &str,
    result: &str,
    has_error: bool,
    cancelled: bool,
    tool_args: Option<serde_json::Value>,
    rtk_original: Option<String>,
    expanded: bool,
) -> ToolCallVariant {
    match tool_name {
        "read" => ToolCallVariant::Read(ReadToolCall::from_args(
            result,
            has_error,
            cancelled,
            tool_args.as_ref(),
            expanded,
        )),
        "write" => ToolCallVariant::Write(WriteToolCall::from_args(
            result,
            has_error,
            cancelled,
            tool_args.as_ref(),
            expanded,
        )),
        "edit" => ToolCallVariant::Edit(EditToolCall::from_args(
            result,
            has_error,
            cancelled,
            tool_args.as_ref(),
            expanded,
        )),
        "bash" => ToolCallVariant::Bash(BashToolCall::from_args(
            result,
            has_error,
            cancelled,
            tool_args.as_ref(),
            rtk_original,
            expanded,
        )),
        _ => ToolCallVariant::Unknown(UnknownToolCall {
            tool_name: tool_name.to_string(),
            result: result.to_string(),
            has_error,
            cancelled,
            expanded,
        }),
    }
}
