//! Tests for the subagent card's data model and outcome tokens.
//!
//! Covers `SubagentToolCall` construction, the transcript mutation methods that
//! `agent_events.rs` drives, and the `outcome_token` derivations.
//!
//! Rust guideline compliant 2026-12-06

use super::subagent::{
    NestedToolCall, SubagentStatus, SubagentToolCall, TranscriptEntry, outcome_token,
};
use crate::tui::theme::Theme;

// ---------------------------------------------------------------------------
// Construction, status, header
// ---------------------------------------------------------------------------

/// A new card starts Running, with an empty transcript and no result.
#[test]
fn subagent_new_running() {
    let card = SubagentToolCall::new("id", "research", "Find the auth module", 128_000);
    assert_eq!(card.name, "research");
    assert_eq!(card.task, "Find the auth module");
    assert_eq!(card.status, SubagentStatus::Running);
    assert_eq!(card.prompt_tokens, 0);
    assert_eq!(card.percent(), 0);
    assert!(card.result.is_none());
    assert!(card.transcript.is_empty());
}

/// The context percentage is `prompt_tokens / context_window`, clamped to 100.
#[test]
fn subagent_percent() {
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.prompt_tokens = 250;
    assert_eq!(card.percent(), 25);
    card.prompt_tokens = 1000;
    assert_eq!(card.percent(), 100);
    card.prompt_tokens = 2000;
    assert_eq!(card.percent(), 100, "must clamp");
}

/// A zero context window yields 0% rather than dividing by zero.
#[test]
fn subagent_percent_zero_window() {
    let mut card = SubagentToolCall::new("id", "research", "task", 0);
    card.prompt_tokens = 500;
    assert_eq!(card.percent(), 0);
}

/// The header names the subagent, its status, and the context window.
#[test]
fn subagent_header_text_running() {
    let card = SubagentToolCall::new("id", "research", "task", 128_000);
    let header = card.header_text();
    assert!(header.contains("agent · research"), "{header}");
    assert!(header.contains("running"), "{header}");
    assert!(header.contains("128.0k"), "{header}");
}

/// A step-limited run says so in the header.
#[test]
fn subagent_header_text_step_limited() {
    let mut card = SubagentToolCall::new("id", "review", "task", 128_000);
    card.step_limited = true;
    assert!(card.header_text().contains("step limit"));
}

/// Subagent color while running, error on error, warning on cancel.
#[test]
fn subagent_header_color() {
    let theme = Theme::gh_dark();
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    assert_eq!(card.header_color(&theme), theme.status_subagent);
    card.status = SubagentStatus::Error;
    assert_eq!(card.header_color(&theme), theme.error);
    card.status = SubagentStatus::Cancelled;
    assert_eq!(card.header_color(&theme), theme.warning);
}

/// The four `(has_error, cancelled)` combos map to terminal statuses.
#[test]
fn subagent_status_from_outcome() {
    assert_eq!(
        SubagentStatus::from_outcome(true, true),
        SubagentStatus::Error
    );
    assert_eq!(
        SubagentStatus::from_outcome(true, false),
        SubagentStatus::Error
    );
    assert_eq!(
        SubagentStatus::from_outcome(false, true),
        SubagentStatus::Cancelled
    );
    assert_eq!(
        SubagentStatus::from_outcome(false, false),
        SubagentStatus::Done
    );
}

/// `NestedToolCall::from_args` picks the right arg per tool and starts pending.
#[test]
fn nested_tool_call_from_args() {
    let bash =
        NestedToolCall::from_args("call-1", "bash", &serde_json::json!({"command": "ls -la"}));
    assert_eq!(bash.name, "bash");
    assert_eq!(bash.target, "ls -la");
    assert!(bash.pending);
    assert!(!bash.has_error);
    assert!(bash.outcome.is_none());

    let read = NestedToolCall::from_args(
        "call-1",
        "read",
        &serde_json::json!({"path": "src/main.rs"}),
    );
    assert_eq!(read.target, "src/main.rs");

    let skill = NestedToolCall::from_args(
        "call-1",
        "activate_skill",
        &serde_json::json!({"name": "review"}),
    );
    assert_eq!(skill.target, "review");

    let unknown = NestedToolCall::from_args("call-1", "frobnicate", &serde_json::json!({}));
    assert_eq!(unknown.target, "unknown");
}

// ---------------------------------------------------------------------------
// Outcome tokens (R-5)
// ---------------------------------------------------------------------------

/// The derived token per tool, plus the guarded fallbacks.
#[test]
fn outcome_token_table() {
    let cases: &[(&str, &str, bool, bool, &str)] = &[
        // tool, result, has_error, cancelled, expected
        ("bash", "hi\nExit code: 0", false, false, "exit 0"),
        ("bash", "boom\nExit code: 127", false, false, "exit 127"),
        // No `Exit code:` trailer (the timeout path) → line-count fallback.
        (
            "bash",
            "timed out after 30s\ntry again",
            false,
            false,
            "2 lines",
        ),
        (
            "read",
            "Showing lines 100-149 of 400:\ncontent",
            false,
            false,
            "50 lines",
        ),
        (
            "read",
            "Showing lines 1-1 of 9:\ncontent",
            false,
            false,
            "1 line",
        ),
        (
            "write",
            "Successfully wrote 412 bytes to a.rs",
            false,
            false,
            "412 bytes",
        ),
        (
            "edit",
            "Successfully replaced 1 block(s) in a.rs.",
            false,
            false,
            "1 edit",
        ),
        (
            "edit",
            "Successfully replaced 3 block(s) in a.rs.",
            false,
            false,
            "3 edits",
        ),
        // grep: header count, singularized, file count dropped.
        (
            "grep",
            "1 match in 1 file\na.txt:1:needle",
            false,
            false,
            "1 match",
        ),
        (
            "grep",
            "12 matches in 3 files\na.txt:1:x\nb.txt:2:y",
            false,
            false,
            "12 matches",
        ),
        // Cap-hint lines after the header do not affect the token.
        (
            "grep",
            "2 matches in 1 file\na.txt:1:x\na.txt:2:y\n\nResults capped at 2 matches",
            false,
            false,
            "2 matches",
        ),
        ("grep", "No matches found", false, false, "no matches"),
        // The IO-warning variant keeps the first line, hence the token.
        (
            "grep",
            "No matches found\n\n[Warning: some files could not be read.]",
            false,
            false,
            "no matches",
        ),
        // find: count headers pass through; empty maps to `no files`.
        ("find", "1 file\na.txt", false, false, "1 file"),
        ("find", "2 files\na\nb", false, false, "2 files"),
        ("find", "1 directory\nsub", false, false, "1 directory"),
        (
            "find",
            "3 directories\nsub\n",
            false,
            false,
            "3 directories",
        ),
        ("find", "1 entry\nx", false, false, "1 entry"),
        ("find", "No files found", false, false, "no files"),
        // ls: count headers pass through; empty maps to `empty`.
        ("ls", "1 entry\nfoo\tfile\t1 B", false, false, "1 entry"),
        ("ls", "7 entries\na\tb\n", false, false, "7 entries"),
        ("ls", "Directory is empty", false, false, "empty"),
        (
            "ls",
            "Directory is empty\n\n[Warning: some entries could not be read.]",
            false,
            false,
            "empty",
        ),
        // Malformed headers fall back to the line count.
        ("grep", "many matches", false, false, "1 line"),
        ("find", "files found", false, false, "1 line"),
        ("ls", "Directory is emptyish", false, false, "1 line"),
        // Unknown tool → line-count fallback.
        ("frobnicate", "one\ntwo\nthree", false, false, "3 lines"),
        // Degenerate inputs.
        ("bash", "", false, false, ""),
        ("read", "not the expected shape", false, false, "1 line"),
    ];
    for (tool, result, has_error, cancelled, expected) in cases {
        assert_eq!(
            &outcome_token(tool, result, *has_error, *cancelled),
            expected,
            "{tool} / {result:?}"
        );
    }
}

/// `has_error` and `cancelled` outrank any parsed token.
#[test]
fn outcome_token_error_wins_over_parsed() {
    assert_eq!(
        outcome_token("bash", "hi\nExit code: 0", true, false),
        "error"
    );
    assert_eq!(
        outcome_token("bash", "hi\nExit code: 0", false, true),
        "cancelled"
    );
    // Cancellation outranks an error flag.
    assert_eq!(
        outcome_token("read", "Showing lines 1-9 of 9:", true, true),
        "cancelled"
    );
    // The search tools follow the same precedence over their headers.
    assert_eq!(
        outcome_token("grep", "3 matches in 1 file", true, false),
        "error"
    );
    assert_eq!(outcome_token("find", "2 files", false, true), "cancelled");
    assert_eq!(outcome_token("ls", "2 entries", true, true), "cancelled");
}

// ---------------------------------------------------------------------------
// Transcript mutation (R-4, R-6, R-7)
// ---------------------------------------------------------------------------

/// Consecutive chunks of the same kind merge into one entry.
#[test]
fn push_text_merges_consecutive_chunks() {
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_text("Hello, ");
    card.push_text("world");
    assert_eq!(card.transcript.len(), 1);
    assert!(
        matches!(&card.transcript[0], TranscriptEntry::Text { text } if text == "Hello, world")
    );
}

/// Reasoning chunks merge the same way, and stay separate from prose.
#[test]
fn push_reasoning_merges_and_separates_from_text() {
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_reasoning("think ");
    card.push_reasoning("more");
    card.push_text("answer");
    assert_eq!(card.transcript.len(), 2);
    assert!(
        matches!(&card.transcript[0], TranscriptEntry::Reasoning { text } if text == "think more")
    );
    assert!(matches!(&card.transcript[1], TranscriptEntry::Text { text } if text == "answer"));
}

/// The transcript keeps production order across all three kinds (R-4).
#[test]
fn transcript_preserves_production_order() {
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_reasoning("r1");
    card.push_text("t1");
    card.push_tool("call-1", "read", &serde_json::json!({"path": "a.rs"}));
    card.push_text("t2");
    card.push_reasoning("r2");

    let kinds: Vec<&str> = card
        .transcript
        .iter()
        .map(|e| match e {
            TranscriptEntry::Tool(_) => "tool",
            TranscriptEntry::Text { .. } => "text",
            TranscriptEntry::Reasoning { .. } => "reasoning",
        })
        .collect();
    assert_eq!(kinds, ["reasoning", "text", "tool", "text", "reasoning"]);
}

/// `finish_tool` clears `pending` and records the derived outcome token.
///
/// The target is the call's *arguments* and must survive the call completing
/// (R-5) — output never overwrites it.
#[test]
fn finish_tool_records_outcome() {
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool("call-1", "bash", &serde_json::json!({"command": "ls -la"}));
    card.finish_tool("call-1", "files\nExit code: 0", false, false);

    let Some(TranscriptEntry::Tool(call)) = card.transcript.first() else {
        panic!("expected a tool entry");
    };
    assert!(!call.pending);
    assert!(!call.has_error);
    assert_eq!(call.outcome.as_deref(), Some("exit 0"));
    assert_eq!(call.target, "ls -la", "the target must survive the call");
}

/// Prose arriving after a call still lands the outcome on that call — the
/// search goes back for the last *pending* tool, not the trailing entry.
#[test]
fn finish_tool_finds_past_interleaved_entries() {
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool("call-1", "read", &serde_json::json!({"path": "a.rs"}));
    card.push_text("let me look closer");
    card.push_reasoning("hmm");
    card.finish_tool("call-1", "Showing lines 10-19 of 99:\nx", false, false);

    let Some(TranscriptEntry::Tool(call)) = card
        .transcript
        .iter()
        .find(|e| matches!(e, TranscriptEntry::Tool(_)))
    else {
        panic!("expected a tool entry");
    };
    assert!(!call.pending);
    assert_eq!(call.outcome.as_deref(), Some("10 lines"));
    // The interleaved entries are untouched.
    assert_eq!(card.transcript.len(), 3);
}

/// `finish_tool` with nothing pending is a silent no-op.
#[test]
fn finish_tool_without_pending_is_noop() {
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool("call-1", "bash", &serde_json::json!({"command": "ls"}));
    card.finish_tool("call-1", "ok\nExit code: 0", false, false);
    card.finish_tool("call-1", "again\nExit code: 1", false, false);

    let Some(TranscriptEntry::Tool(call)) = card.transcript.first() else {
        panic!("expected a tool entry");
    };
    assert_eq!(
        call.outcome.as_deref(),
        Some("exit 0"),
        "the first outcome wins"
    );
}

/// Outcomes are attributed by `tool_call_id`, not by position (review pass 3,
/// M-3). The old LIFO scan happened to be right only while tool execution stayed
/// sequential; with two calls open at once it could hand one call's result to
/// the other.
#[test]
fn finish_tool_matches_by_id_not_position() {
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool(
        "call-a",
        "bash",
        &serde_json::json!({"command": "cargo build"}),
    );
    card.push_tool("call-b", "read", &serde_json::json!({"path": "b.rs"}));

    // Resolve the *first* call while the second is still open — the exact
    // interleaving a LIFO scan gets wrong.
    card.finish_tool("call-a", "finished\nExit code: 0", false, false);

    let outcomes: Vec<(&str, Option<&str>)> = card
        .transcript
        .iter()
        .filter_map(|e| match e {
            TranscriptEntry::Tool(c) => Some((c.id.as_str(), c.outcome.as_deref())),
            _ => None,
        })
        .collect();
    assert_eq!(
        outcomes,
        vec![("call-a", Some("exit 0")), ("call-b", None)],
        "the outcome must land on the row whose id matched"
    );
}

/// A result whose id matches no open row falls back to the most recent pending
/// row, so an id-less provider cannot lose the outcome entirely.
#[test]
fn finish_tool_falls_back_to_pending_when_id_is_unknown() {
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.push_tool("", "bash", &serde_json::json!({"command": "ls"}));
    card.finish_tool("unmatched-id", "files\nExit code: 0", false, false);

    let Some(TranscriptEntry::Tool(call)) = card.transcript.first() else {
        panic!("expected a tool entry");
    };
    assert!(!call.pending);
    assert_eq!(call.outcome.as_deref(), Some("exit 0"));
}

/// Two adjacent thinking blocks stay two rows (review pass 4, L-1).
///
/// The provider emits `ThinkingStart` per block, and that opens a fresh row.
/// Merging them instead would report one row whose token count is the sum, hiding
/// how many thinking steps the subagent took.
#[test]
fn adjacent_thinking_blocks_stay_separate_rows() {
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    // ThinkingStart, a chunk, ThinkingStart, a chunk.
    card.start_reasoning_block();
    card.push_reasoning("first block");
    card.start_reasoning_block();
    card.push_reasoning("second block");

    let rows: Vec<&str> = card
        .transcript
        .iter()
        .filter_map(|e| match e {
            TranscriptEntry::Reasoning { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(rows, ["first block", "second block"], "one row per block");
}

/// A stray empty `Reasoning` delta must not open a row of its own: the row would
/// render as a phantom "0 tokens" thinking step. It merges into the open block.
#[test]
fn empty_reasoning_chunk_does_not_open_a_row() {
    let mut card = SubagentToolCall::new("id", "research", "task", 1000);
    card.start_reasoning_block();
    card.push_reasoning("block");
    card.push_reasoning("");

    let rows = card
        .transcript
        .iter()
        .filter(|e| matches!(e, TranscriptEntry::Reasoning { .. }))
        .count();
    assert_eq!(
        rows, 1,
        "the empty delta merged instead of opening a second row"
    );
}

/// The line-count fallback singularizes, matching `read_lines_token` and
/// `edit_blocks_token` (review pass 4, L-2).
#[test]
fn outcome_tokens_singularize() {
    assert_eq!(
        outcome_token("read", "Showing lines 5-5 of 9:\nx", false, false),
        "1 line"
    );
    assert_eq!(outcome_token("bash", "only\n", false, false), "1 line");
    assert_eq!(outcome_token("bash", "two\nlines", false, false), "2 lines");
}
