//! Tests for the `read` card's header range metadata (R-1, R-3) and the
//! error-path argument handling.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::read::{read_observed_range, read_range_from_args, read_range_meta};
use super::{ReadToolCall, ToolCallMessage, ToolCallVariant};
use crate::agent::token_estimation::TokenEstimator;
use crate::tui::theme::Theme;

// ---------------------------------------------------------------------------
// read_range_meta (R-1)
// ---------------------------------------------------------------------------

#[test]
fn range_meta_both_offset_and_limit() {
    assert_eq!(
        read_range_meta(Some(100), Some(50)).as_deref(),
        Some(" :100-149")
    );
}

#[test]
fn range_meta_offset_only() {
    assert_eq!(read_range_meta(Some(100), None).as_deref(), Some(" :100+"));
}

#[test]
fn range_meta_limit_only() {
    assert_eq!(read_range_meta(None, Some(50)).as_deref(), Some(" :1-50"));
}

#[test]
fn range_meta_neither_is_absent() {
    assert_eq!(read_range_meta(None, None), None);
}

#[test]
fn range_meta_single_line_range() {
    assert_eq!(read_range_meta(Some(7), Some(1)).as_deref(), Some(" :7-7"));
}

#[test]
fn range_meta_zero_limit_counts_as_absent() {
    assert_eq!(
        read_range_meta(Some(100), Some(0)).as_deref(),
        Some(" :100+")
    );
    assert_eq!(read_range_meta(None, Some(0)), None);
}

#[test]
fn range_meta_saturates_on_extreme_values() {
    // `offset + limit - 1` must not overflow in debug builds.
    let got = read_range_meta(Some(u64::MAX), Some(u64::MAX)).unwrap();
    assert!(got.starts_with(" :"), "unexpected shape: {got:?}");
    assert_eq!(got.matches('-').count(), 1, "unexpected shape: {got:?}");
}

// ---------------------------------------------------------------------------
// read_range_from_args (R-3's data source)
// ---------------------------------------------------------------------------

#[test]
fn range_from_args_reads_offset_and_limit() {
    let args = serde_json::json!({ "path": "src/main.rs", "offset": 100, "limit": 50 });
    assert_eq!(read_range_from_args(&args).as_deref(), Some(" :100-149"));
}

#[test]
fn range_from_args_absent_keys() {
    let args = serde_json::json!({ "path": "src/main.rs" });
    assert_eq!(read_range_from_args(&args), None);
}

#[test]
fn range_from_args_ignores_non_numeric_values() {
    let args = serde_json::json!({ "path": "src/main.rs", "offset": "100", "limit": serde_json::Value::Null });
    assert_eq!(read_range_from_args(&args), None);
}

// ---------------------------------------------------------------------------
// ReadToolCall::from_args — the error path keeps the range
// ---------------------------------------------------------------------------

#[test]
fn from_args_error_keeps_range() {
    let args = serde_json::json!({ "path": "src/main.rs", "offset": 100, "limit": 50 });
    let read = ReadToolCall::from_args("Error: no such file", true, false, Some(&args), false);
    assert!(read.has_error);
    assert_eq!(read.offset, Some(100));
    assert_eq!(read.limit, Some(50));
    assert_eq!(read.total_lines, None);
}

#[test]
fn from_args_error_without_range() {
    let args = serde_json::json!({ "path": "src/main.rs" });
    let read = ReadToolCall::from_args("Error: no such file", true, false, Some(&args), false);
    assert_eq!(read.offset, None);
    assert_eq!(read.limit, None);
}

#[test]
fn from_args_success_parses_range() {
    let args = serde_json::json!({ "path": "src/main.rs", "offset": 10, "limit": 5 });
    let read = ReadToolCall::from_args(
        "Showing lines 10-14 of 100:\nfn main() {}",
        false,
        false,
        Some(&args),
        false,
    );
    assert!(!read.has_error);
    assert_eq!(read.offset, Some(10));
    assert_eq!(read.limit, Some(5));
    assert_eq!(read.total_lines, Some(100));
}

// ---------------------------------------------------------------------------
// Rendered header (R-2, R-3)
// ---------------------------------------------------------------------------

/// Read the card's header row (row 0 of the buffer) as a string.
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

/// AC-2: an over-wide header head-truncates the path and keeps the range.
#[test]
fn rendered_header_truncates_path_and_keeps_range() {
    let args = serde_json::json!({
        "path": "src/tui/messages/tool_call/subagent.rs",
        "offset": 100,
        "limit": 50,
    });
    let read = ReadToolCall::from_args(
        "Showing lines 100-149 of 400:\nx",
        false,
        false,
        Some(&args),
        false,
    );
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Read(read),
    };

    let header = header_row(&msg, 40);
    assert!(
        header.contains('…'),
        "path must be head-truncated: {header:?}"
    );
    assert!(
        header.contains("subagent.rs"),
        "filename must survive: {header:?}"
    );
    assert!(
        header.contains(":100-149"),
        "range must survive: {header:?}"
    );
}

/// AC-2: a header that fits keeps the path verbatim.
#[test]
fn rendered_header_keeps_a_path_that_fits() {
    let args = serde_json::json!({ "path": "src/main.rs", "offset": 100, "limit": 50 });
    let read = ReadToolCall::from_args(
        "Showing lines 100-149 of 400:\nx",
        false,
        false,
        Some(&args),
        false,
    );
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Read(read),
    };

    let header = header_row(&msg, 60);
    assert!(header.contains("read: src/main.rs :100-149"), "{header:?}");
}

/// AC-3: the pending card shows the range from call start.
#[test]
fn rendered_pending_read_header_shows_range() {
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Pending {
            tool_name: "read".to_string(),
            tool_args: serde_json::json!({ "path": "src/main.rs", "offset": 100, "limit": 50 }),
            output: String::new(),
            animation_start: None,
            effect_added: false,
        },
    };

    let header = header_row(&msg, 60);
    assert!(header.contains("read: src/main.rs :100-149"), "{header:?}");
}

// ---------------------------------------------------------------------------
// read_observed_range (M-1) — the result beats the request
// ---------------------------------------------------------------------------

#[test]
fn observed_range_reads_the_result_header() {
    assert_eq!(
        read_observed_range("Showing lines 100-149 of 400:\nfn main() {}").as_deref(),
        Some(" :100-149")
    );
}

#[test]
fn observed_range_absent_for_other_first_lines() {
    assert_eq!(read_observed_range("Error: no such file"), None);
    assert_eq!(read_observed_range(""), None);
    assert_eq!(read_observed_range("Showing first 50 lines:"), None);
}

/// A request that overshoots the file must not contradict the body: the tool
/// served 300 lines, so the header says 300, not the requested 5000.
#[test]
fn rendered_header_reports_the_served_range_not_the_request() {
    let args = serde_json::json!({ "path": "src/main.rs", "limit": 5000 });
    let read = ReadToolCall::from_args(
        "Showing lines 1-300 of 300:\nfn main() {}",
        false,
        false,
        Some(&args),
        false,
    );
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Read(read),
    };

    let header = header_row(&msg, 60);
    assert!(
        header.contains(":1-300"),
        "observed range expected: {header:?}"
    );
    assert!(
        !header.contains("5000"),
        "the request must not leak: {header:?}"
    );
}

/// A result with no `Showing lines` header falls back to the requested range.
#[test]
fn rendered_header_falls_back_to_the_request() {
    let args = serde_json::json!({ "path": "src/main.rs", "offset": 100, "limit": 50 });
    let read = ReadToolCall::from_args("raw content, no header", false, false, Some(&args), false);
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Read(read),
    };

    let header = header_row(&msg, 60);
    assert!(header.contains(":100-149"), "{header:?}");
}

/// AC-3: a pending card without a range is unchanged.
#[test]
fn rendered_pending_read_header_without_range() {
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Pending {
            tool_name: "read".to_string(),
            tool_args: serde_json::json!({ "path": "src/main.rs" }),
            output: String::new(),
            animation_start: None,
            effect_added: false,
        },
    };

    let header = header_row(&msg, 60);
    // Review L-52: the right border cell (col 59) is now "┐" instead of a
    // space, so trim() leaves it. Strip the trailing border char.
    let trimmed = header.trim_end_matches('┐').trim();
    assert_eq!(trimmed, "read: src/main.rs", "{header:?}");
}
