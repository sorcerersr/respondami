//! Tests for the subagent card's rendered body — the live transcript, the
//! finished result, and the height each implies.
//!
//! Rust guideline compliant 2026-12-06

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui_md::HeightAware;
use unicode_width::UnicodeWidthStr;

use super::subagent::{SubagentStatus, SubagentToolCall};
use super::{ToolCallMessage, ToolCallVariant};
use crate::agent::token_estimation::TokenEstimator;
use crate::tui::theme::Theme;

/// The body width the render tests assume (80-column card minus the borders).
const WIDTH: usize = 80;
const BODY_WIDTH: usize = WIDTH - 2;

/// Render a running card into a buffer and return it.
fn render_running(card: &SubagentToolCall, theme: &Theme) -> Buffer {
    let area = Rect::new(0, 0, WIDTH as u16, 17);
    let mut buf = Buffer::empty(area);
    card.render_into(area, &mut buf, theme, &TokenEstimator::heuristic());
    buf
}

/// Concatenate a rendered row's spans into one string.
fn row_text(line: &ratatui::text::Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

// ---------------------------------------------------------------------------
// Live body geometry (R-10: the running card keeps its fixed 15-line body)
// ---------------------------------------------------------------------------

/// The live body is always exactly 15 rows, whatever the transcript holds.
#[test]
fn content_lines_is_fixed_height() {
    let theme = Theme::gh_dark();
    let card = SubagentToolCall::new("id", "research", "task", 1000);
    assert_eq!(
        card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH)
            .len(),
        15
    );

    let mut busy = SubagentToolCall::new("id", "research", "task", 1000);
    for i in 0..40 {
        busy.push_tool(
            "call-1",
            "read",
            &serde_json::json!({"path": format!("f{i}.rs")}),
        );
    }
    assert_eq!(
        busy.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH)
            .len(),
        15
    );
}

/// The live view follows the tail: the oldest rows scroll out with a marker and
/// the newest stay visible.
#[test]
fn content_lines_bottom_follows() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "review", "Review the staged changes", 1000);
    // 1 task + 1 blank + 30 tool rows = 32 body lines; the window keeps 14.
    for i in 0..30 {
        card.push_tool(
            "call-1",
            "read",
            &serde_json::json!({"path": format!("src/f{i}.rs")}),
        );
    }

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    assert_eq!(lines.len(), 15);
    assert!(
        lines[0].to_string().contains("18 lines above"),
        "{}",
        lines[0]
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.to_string().contains("Review the staged changes")),
        "the task must scroll off the top"
    );
    assert!(
        lines.iter().any(|l| l.to_string().contains("src/f29.rs")),
        "the newest row must be visible"
    );
    assert!(
        !lines.iter().any(|l| l.to_string().contains("src/f0.rs")),
        "the oldest row must scroll off"
    );
}

/// A short transcript shows the task and no marker.
#[test]
fn content_lines_short_transcript_has_no_marker() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "line1\nline2", 1000);
    card.push_tool("call-1", "read", &serde_json::json!({"path": "a.rs"}));
    card.push_text("done");

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    assert_eq!(lines.len(), 15);
    assert!(lines[0].to_string().contains("line1"));
    assert!(!lines.iter().any(|l| l.to_string().contains("lines above")));
}

// ---------------------------------------------------------------------------
// The three row shapes (R-4, R-6, R-7)
// ---------------------------------------------------------------------------

/// Prose, tool rows, and reasoning appear in production order, ungrouped.
#[test]
fn content_lines_is_one_ordered_stream() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_text("Let me check.");
    card.push_tool(
        "call-1",
        "bash",
        &serde_json::json!({"command": "git status"}),
    );
    card.push_reasoning("which file changed?");
    card.push_text("It is mod.rs.");

    let rendered: Vec<String> = card
        .content_lines(&theme, &TokenEstimator::heuristic(), WIDTH)
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    let pos = |needle: &str| {
        rendered
            .iter()
            .position(|r| r.contains(needle))
            .expect(needle)
    };
    assert!(pos("Let me check.") < pos("git status"));
    assert!(pos("git status") < pos("tokens"));
    assert!(pos("tokens") < pos("It is mod.rs."));
}

/// A prose entry contributes its first line only (R-6).
#[test]
fn content_lines_text_is_first_line_only() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_text("first line\nsecond line\nthird line");

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    let text: String = lines
        .iter()
        .map(std::string::ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("first line"));
    assert!(
        !text.contains("second line"),
        "only the first line may render"
    );
    assert!(!text.contains("third line"));
}

/// A blank first line still occupies a row, so the stream's ordering holds.
#[test]
fn content_lines_blank_first_line_still_renders() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_text("\nvisible second line");
    // A tool row between the two prose entries keeps them as separate entries.
    card.push_tool("call-1", "read", &serde_json::json!({"path": "a.rs"}));
    card.push_text("after");

    let rows: Vec<String> = card
        .content_lines(&theme, &TokenEstimator::heuristic(), WIDTH)
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    // Row 0 = task, row 1 = the separator blank, row 2 = the blank first line,
    // row 3 = the tool, row 4 = the next prose entry.
    assert_eq!(rows[0].trim(), "task");
    assert!(rows[1].trim().is_empty(), "separator");
    assert!(
        rows[2].trim().is_empty(),
        "the blank row must not be skipped"
    );
    assert!(rows[3].contains("a.rs"), "the tool row must follow");
    assert!(rows[4].contains("after"), "ordering must not desync");
}

/// A reasoning row shows its token count and never its text (R-7).
#[test]
fn content_lines_reasoning_shows_tokens_only() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    // 4800 chars at 4.0 chars/token = 1200 tokens → "1.2k tokens".
    card.push_reasoning(&"x".repeat(4800));

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    let text: String = lines
        .iter()
        .map(std::string::ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("1.2k tokens"), "{text}");
    assert!(text.contains("thinking"));
    // The raw reasoning text must not leak.
    assert!(!text.contains(&"x".repeat(20)));
}

/// Small token counts render un-scaled.
#[test]
fn content_lines_reasoning_small_count() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_reasoning(&"x".repeat(40)); // 40 / 4.0 = 10 tokens

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    let text: String = lines
        .iter()
        .map(std::string::ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("10 tokens"), "{text}");
}

// ---------------------------------------------------------------------------
// Target truncation with an outcome reserve (R-5)
// ---------------------------------------------------------------------------

/// The outcome token survives truncation of an over-long target.
#[test]
fn tool_row_reserves_room_for_outcome() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool(
        "call-1",
        "read",
        &serde_json::json!({"path": "src/tui/messages/tool_call/subagent.rs"}),
    );
    card.finish_tool("call-1", "Showing lines 1-412 of 412:\nx", false, false);

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    let row = lines
        .iter()
        .find(|l| l.to_string().contains("read"))
        .expect("tool row");
    let text = row_text(row);
    assert!(text.contains("412 lines"), "outcome lost: {text}");
    assert!(text.contains("subagent.rs"), "filename lost: {text}");
    assert!(
        row.width() <= BODY_WIDTH,
        "row overflows: {} cols",
        row.width()
    );
}

/// A grep no-match renders its pattern and `no matches` (not `unknown` /
/// `1 line`), with the success marker — no-match is a success.
#[test]
fn grep_no_match_row_shows_pattern_and_no_matches() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "review", "task", 1000);
    card.push_tool("call-1", "grep", &serde_json::json!({"pattern": "fixme"}));
    card.finish_tool("call-1", "No matches found", false, false);

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    let row = lines
        .iter()
        .find(|l| l.to_string().contains("grep"))
        .expect("tool row");
    let text = row_text(row);
    assert!(text.contains("fixme"), "pattern missing: {text}");
    assert!(text.contains("no matches"), "outcome missing: {text}");
    assert!(text.contains('✓'), "success marker missing: {text}");
    assert!(!text.contains("unknown"), "stale unknown: {text}");
}

/// Commands keep their head; paths keep their tail. The path is long enough to
/// need a cut at this width.
#[test]
fn tool_row_truncation_direction_follows_target_kind() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool(
        "call-1",
        "bash",
        &serde_json::json!({"command": format!("cargo clippy {} --all-targets --all-features -- -D warnings", "--extra".repeat(8))}),
    );
    card.push_tool(
        "call-2",
        "read",
        &serde_json::json!({"path": "src/tui/messages/tool_call/a_much_longer_directory_name/subagent.rs"}),
    );

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    let bash = lines
        .iter()
        .find(|l| l.to_string().contains("cargo"))
        .expect("bash row");
    let read = lines
        .iter()
        .find(|l| l.to_string().contains("subagent.rs"))
        .expect("read row");
    assert!(bash.to_string().starts_with("▸ bash"), "{}", bash);
    assert!(bash.to_string().contains("cargo clippy"), "{}", bash);
    assert!(
        bash.to_string().ends_with('…'),
        "command head kept, tail cut: {bash}"
    );
    assert!(
        read.to_string().contains('…'),
        "path head must be cut: {read}"
    );
    assert!(
        read.to_string().contains("subagent.rs"),
        "path tail must survive: {read}"
    );
}

/// No row wraps: every rendered row fits the body width.
#[test]
fn content_lines_never_wraps() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool(
        "call-1",
        "bash",
        &serde_json::json!({"command": "z".repeat(500)}),
    );
    card.push_text(&"y".repeat(500));
    card.push_reasoning(&"x".repeat(500));

    for line in card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH) {
        assert!(
            line.width() <= BODY_WIDTH,
            "row wraps: {} cols",
            line.width()
        );
    }
}

// ---------------------------------------------------------------------------
// Finished body (R-8) and heights
// ---------------------------------------------------------------------------

/// The finished body is the whole result, unbounded.
#[test]
fn final_lines_is_unbounded() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.status = SubagentStatus::Done;
    card.result = Some(
        (1..=50)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );

    let lines = card.final_lines(&theme);
    assert_eq!(lines.len(), 50);
    assert!(lines.first().unwrap().to_string().contains("line 1"));
    assert!(lines.last().unwrap().to_string().contains("line 50"));
}

/// The finished card's height follows the result, past the live card's cap.
#[test]
fn height_finished_follows_result() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.status = SubagentStatus::Done;
    card.result = Some(
        (1..=40)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Subagent(card),
    };
    assert_eq!(msg.height(WIDTH, &theme), 42, "2 header + 40 content");
}

/// A running card is a fixed 17 rows (2 header + 15 content).
#[test]
fn height_running_is_fixed() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    for i in 0..40 {
        card.push_tool(
            "call-1",
            "read",
            &serde_json::json!({"path": format!("f{i}.rs")}),
        );
    }
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Subagent(card),
    };
    assert_eq!(msg.height(WIDTH, &theme), 17);
}

/// A card whose status has already turned terminal but whose `result` has not
/// landed yet must keep showing its transcript (review pass 3, M-4).
///
/// `status` flips to `Done` on the child's own `Subagent{Done}` event, but
/// `result` is written later by the *parent's* `ToolCallDone` while the oneshot
/// resolves. The draw runs at the top of every event-loop iteration, so gating
/// on status alone collapses the card to `(no output)` for at least one frame —
/// 17 transcript rows blinking down to 3 and back.
#[test]
fn terminal_status_without_result_keeps_the_transcript() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_text("working on it");
    // The child finished; the parent's ToolCallDone has not arrived yet.
    card.status = SubagentStatus::Done;
    assert!(!card.has_final_result(), "precondition: no result yet");

    let buf = render_running(&card, &theme);
    let body: String = buf
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(
        body.contains("working on it"),
        "transcript missing: {body:?}"
    );
    assert!(
        !body.contains("no output"),
        "flashed the placeholder: {body:?}"
    );

    // The cached height must describe the same body, or the card is clipped
    // against the transcript it is drawing.
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Subagent(card),
    };
    assert_eq!(msg.height(WIDTH, &theme), 17, "still the live geometry");
}

/// The same window on the `Error` status, which the old gate also treated as
/// finished.
#[test]
fn error_status_without_result_keeps_the_transcript() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_text("hitting a wall");
    card.status = SubagentStatus::Error;

    let buf = render_running(&card, &theme);
    let body: String = buf
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(
        body.contains("hitting a wall"),
        "transcript missing: {body:?}"
    );
    assert!(!body.contains("no output"), "{body:?}");
}

/// An empty finished result falls back to a placeholder, not to nothing.
#[test]
fn final_lines_placeholder() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.status = SubagentStatus::Done;
    card.result = Some("   ".to_string());
    assert_eq!(card.final_lines(&theme).len(), 1);
    assert!(
        card.final_lines(&theme)[0]
            .to_string()
            .contains("no output")
    );
}

/// A running card renders its transcript, never `final_lines`. The two body
/// paths are split on status at both call sites, so `final_lines` carries no
/// running branch of its own.
#[test]
fn running_card_renders_transcript_not_final_lines() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_text("working on it");

    let buf = render_running(&card, &theme);
    let body: String = buf
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(
        body.contains("working on it"),
        "transcript missing: {body:?}"
    );
    assert!(!body.contains("no output"), "{body:?}");
}

// ---------------------------------------------------------------------------
// Buffer rendering
// ---------------------------------------------------------------------------

/// The bottom row is the standard border, not a filled bar.
#[test]
fn subagent_bottom_border_restored() {
    let theme = Theme::gh_dark();
    let card = SubagentToolCall::new("id", "research", "task", 1000);
    let buf = render_running(&card, &theme);
    assert_eq!(
        buf[(40, 16)].bg,
        theme.bg,
        "interior must be the content bg"
    );
    assert_eq!(
        buf[(0, 16)].fg,
        theme.status_subagent,
        "corner carries the border color"
    );
}

/// Tool names render in the tool's color; an errored call's name is red.
#[test]
fn subagent_nested_name_colors() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool("call-1", "read", &serde_json::json!({"path": "a.rs"}));
    card.push_tool("call-1", "write", &serde_json::json!({"path": "b.rs"}));
    card.push_tool("call-1", "edit", &serde_json::json!({"path": "c.rs"}));
    card.push_tool("call-1", "bash", &serde_json::json!({"command": "ls"}));
    card.push_tool("call-1", "grep", &serde_json::json!({"pattern": "needle"}));
    card.push_tool("call-1", "find", &serde_json::json!({"pattern": "**/*.rs"}));
    card.push_tool("call-1", "ls", &serde_json::json!({"path": "src"}));
    card.push_tool("call-1", "frobnicate", &serde_json::json!({}));
    card.push_tool("call-1", "read", &serde_json::json!({"path": "d.rs"}));
    card.finish_tool("call-1", "", true, false);

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    let names: Vec<_> = lines
        .iter()
        .filter(|l| l.spans.len() >= 2 && l.spans[0].content == "▸ ")
        .collect();
    assert_eq!(names.len(), 9, "expected 9 tool rows, got {}", names.len());
    assert_eq!(
        names[0].spans[1].style.fg,
        Some(theme.tool_read),
        "read → tool_read"
    );
    assert_eq!(
        names[1].spans[1].style.fg,
        Some(theme.tool_write),
        "write → tool_write"
    );
    assert_eq!(
        names[2].spans[1].style.fg,
        Some(theme.tool_edit),
        "edit → tool_edit"
    );
    assert_eq!(
        names[3].spans[1].style.fg,
        Some(theme.tool_bash),
        "bash → tool_bash"
    );
    assert_eq!(
        names[4].spans[1].style.fg,
        Some(theme.tool_grep),
        "grep → tool_grep"
    );
    assert_eq!(
        names[5].spans[1].style.fg,
        Some(theme.tool_find),
        "find → tool_find"
    );
    assert_eq!(
        names[6].spans[1].style.fg,
        Some(theme.tool_ls),
        "ls → tool_ls"
    );
    assert_eq!(
        names[7].spans[1].style.fg,
        Some(theme.tool_error),
        "unknown → tool_error"
    );
    assert_eq!(
        names[8].spans[1].style.fg,
        Some(theme.tool_error),
        "errored → tool_error"
    );
}

/// The marker sits in a fixed column, and the target follows it, regardless of
/// how long the tool name or target is.
#[test]
fn subagent_nested_marker_fixed_column() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool("call-1", "read", &serde_json::json!({"path": "a.rs"}));
    card.push_tool(
        "call-1",
        "bash",
        &serde_json::json!({"command": "a much longer command"}),
    );
    for call in &mut card.transcript {
        if let super::subagent::TranscriptEntry::Tool(c) = call {
            c.pending = false;
        }
    }

    let buf = render_running(&card, &theme);
    // Header = row 0, content from row 1; task = row 1, blank = row 2,
    // so the two tool rows are buffer rows 3 and 4.
    // `Wrap { trim: true }` strips leading whitespace, so `▸` starts at column 1:
    // marker (2) + name (10) = 12 → ✓ at buffer column 13, target at 15.
    for row in [3u16, 4u16] {
        assert_eq!(buf[(13, row)].symbol(), "\u{2713}", "row {row} marker");
        assert_eq!(buf[(15, row)].symbol(), "a", "row {row} target start");
    }
}

/// A pending call shows `⋯` and no outcome.
#[test]
fn subagent_pending_marker() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool(
        "call-1",
        "bash",
        &serde_json::json!({"command": "sleep 10"}),
    );

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    let row = lines
        .iter()
        .find(|l| l.to_string().contains("sleep"))
        .expect("tool row");
    assert!(row.to_string().contains('\u{22ef}'), "{}", row);
    assert!(!row.to_string().contains("exit"), "{}", row);
}

/// A tool name with wide characters must not push the row past the body width:
/// the name field is padded to `NAME_COLUMNS` *display* columns, not characters
/// (M-1). Char-count padding turned a 5-char CJK name into a 15-column span.
#[test]
fn wide_char_tool_name_keeps_the_row_in_budget() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    // 5 CJK chars = 10 display columns: exactly `NAME_COLUMNS`, so `name_field`
    // keeps all of them and the padding must add nothing.
    card.push_tool(
        "call-1",
        "\u{5de5}\u{5177}\u{5de5}\u{5177}\u{5de5}\u{5177}\u{5de5}\u{5177}",
        &serde_json::json!({"path": "a.rs"}),
    );
    // Over-wide: truncated to the field, then padded to exactly the field width.
    card.push_tool(
        "call-1",
        "\u{5de5}\u{5177}\u{5de5}\u{5177}\u{5de5}\u{5177}\u{5de5}\u{5177}\u{5de5}\u{5177}\u{5de5}",
        &serde_json::json!({"path": "b.rs"}),
    );

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    let rows: Vec<_> = lines
        .iter()
        .filter(|l| l.spans.first().is_some_and(|s| s.content == "▸ "))
        .collect();
    assert_eq!(rows.len(), 2, "expected 2 tool rows, got {}", rows.len());
    for row in &rows {
        assert!(
            row.width() <= BODY_WIDTH,
            "wide name overflowed the body: {} cols — {row:?}",
            row.width()
        );
        // The marker still sits at a fixed column, which is what the padding buys.
        assert_eq!(
            row.spans[1].content.as_ref().width(),
            10,
            "name field not 10 cols"
        );
    }
}

/// A user-cancelled call shows `⊘`, never the red `✗` — the agent loop sets
/// `has_error` *and* `cancelled` together for an Esc, and the row is the only
/// place the distinction would otherwise be lost (M-2).
#[test]
fn cancelled_row_is_not_marked_as_a_failure() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool(
        "call-1",
        "bash",
        &serde_json::json!({"command": "cargo build"}),
    );
    card.finish_tool("call-1", "cancelled by user", true, true);

    let lines = card.content_lines(&theme, &TokenEstimator::heuristic(), WIDTH);
    let row = lines
        .iter()
        .find(|l| l.to_string().contains("cargo"))
        .expect("tool row");
    let text = row.to_string();

    assert!(
        text.contains('\u{2298}'),
        "cancelled marker expected: {text:?}"
    );
    assert!(
        !text.contains('\u{2717}'),
        "must not render the failure marker: {text:?}"
    );
    assert!(
        text.contains("cancelled"),
        "outcome token expected: {text:?}"
    );

    // The failure marker still appears for a genuine error.
    let mut failed = SubagentToolCall::new("id", "research", "task", 1000);
    failed.push_tool(
        "call-1",
        "bash",
        &serde_json::json!({"command": "cargo build"}),
    );
    failed.finish_tool("call-1", "Error: link failure", true, false);
    let row = failed
        .content_lines(&theme, &TokenEstimator::heuristic(), WIDTH)
        .into_iter()
        .find(|l| l.to_string().contains("cargo"))
        .expect("tool row");
    assert!(row.to_string().contains('\u{2717}'), "{}", row);
}
